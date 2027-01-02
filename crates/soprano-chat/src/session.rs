//! One conversation with an agent over the Agent Client Protocol (`AgentChatSession.swift`).

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::Utc;
use serde_json::{Map, Value, json};
use soprano_agents::{
    ApprovalDecision, ApprovalKind, ApprovalOption, ApprovalOptions, ApprovalRequest, ChatThread, Date,
    JsonValueExt, TurnItemKind, UserInputOption, UserInputQuestion, UserInputRequest, UserMessage,
};
use soprano_types::{AgentCatalog, AgentProfile, AgentStatus, AgentWaitingReason};

use crate::rpc::{JsonRpcConnection, JsonRpcError, JsonRpcPeer, PeerEvent, PeerSink};
use crate::turn_builder::{AcpToolStyle, AcpTurnBuilder};

/// The process to run: the command line (`argv[0]` is the executable), its working directory
/// and its whole environment. `soprano-launch` builds it (the agent's ACP server run through the
/// user's login shell, like an agent pane, with `SOPRANO_*` variables of a parent pane dropped
/// and `SOPRANO_AGENT_PROFILE` / `SOPRANO_AGENT_NAME` set).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchSpec {
    pub argv: Vec<String>,
    pub cwd: PathBuf,
    pub env: Vec<(String, String)>,
}

/// Which wire protocol the chat tab uses to drive its agent's CLI.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ChatProtocol {
    /// Standard Agent Client Protocol over stdio JSON-RPC 2.0 (`omp`, `opencode`, `agy`, `hermes`).
    Acp,
    /// OpenAI Codex's native `codex app-server --stdio` JSON-RPC 2.0 protocol.
    CodexAppServer,
    /// Anthropic Claude Code's native bidirectional NDJSON `stream-json` protocol.
    ClaudeStreamJson,
}

impl ChatProtocol {
    pub fn for_profile(profile_id: &str) -> Option<Self> {
        match profile_id {
            "omp" | "opencode" | "agy" | "hermes" => Some(Self::Acp),
            "codex" => Some(Self::CodexAppServer),
            "claude-code" => Some(Self::ClaudeStreamJson),
            _ => None,
        }
    }
}

/// How a chat tab starts its agent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentChatLaunch {
    pub profile_id: String,
    pub agent_name: String,
    pub spec: LaunchSpec,
    pub tool_style: AcpToolStyle,
    pub mcp_servers: Vec<Value>,
}

impl AgentChatLaunch {
    /// A launch of `spec` for `profile`, reading omp's tool calls its own way.
    pub fn new(profile: &AgentProfile, spec: LaunchSpec) -> Option<Self> {
        if !Self::supports(&profile.id) {
            return None;
        }
        Some(Self {
            profile_id: profile.id.clone(),
            agent_name: profile.name.clone(),
            spec,
            mcp_servers: Vec::new(),
            tool_style: if profile.id == "omp" { AcpToolStyle::Omp } else { AcpToolStyle::Generic },
        })
    }

    /// Agents a chat tab can run, by profile id.
    pub fn supports(profile_id: &str) -> bool {
        ChatProtocol::for_profile(profile_id).is_some()
    }

    /// The wire protocol this launch uses.
    pub fn protocol(&self) -> ChatProtocol {
        ChatProtocol::for_profile(&self.profile_id).unwrap_or(ChatProtocol::Acp)
    }

    /// The catalog's agents that open as a chat, in catalog order.
    pub fn chat_profiles() -> Vec<AgentProfile> {
        AgentCatalog::shared().all().into_iter().filter(|p| Self::supports(&p.id)).collect()
    }

    /// The working directory as the agent sees it.
    pub fn working_directory(&self) -> String {
        self.spec.cwd.to_string_lossy().into_owned()
    }

    pub fn make_connection(&self) -> JsonRpcConnection {
        JsonRpcConnection::new(
            self.spec.argv.clone(),
            Some(self.spec.cwd.clone()),
            Some(self.spec.env.clone()),
        )
    }

    /// Creates the [`JsonRpcPeer`] appropriate for this agent's protocol.
    pub fn make_peer(&self) -> Box<dyn JsonRpcPeer> {
        match self.protocol() {
            ChatProtocol::Acp => Box::new(self.make_connection()),
            ChatProtocol::CodexAppServer => Box::new(crate::codex_peer::CodexAppServerPeer::new(
                self.spec.argv.clone(),
                Some(self.spec.cwd.clone()),
                Some(self.spec.env.clone()),
            )),
            ChatProtocol::ClaudeStreamJson => Box::new(crate::claude_peer::ClaudeStreamJsonPeer::new(
                self.spec.argv.clone(),
                Some(self.spec.cwd.clone()),
                Some(self.spec.env.clone()),
            )),
        }
    }
}

/// A tool call the agent wants to run once the person allows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentChatPermission {
    pub title: String,
    /// The full command or input when it says more than the title.
    pub detail: Option<String>,
    /// What the tool does, for the approval's heading.
    pub kind: ApprovalKind,
    pub options: Vec<ApprovalOption>,
}

impl AgentChatPermission {
    /// What is being approved: the command, else the title.
    pub fn subject(&self) -> String {
        match &self.detail {
            Some(detail) => detail.clone(),
            None => self.title.strip_prefix("$ ").unwrap_or(&self.title).to_owned(),
        }
    }

    /// Why the agent asks: its title, when the command says what runs.
    pub fn reason(&self) -> Option<String> {
        self.detail.as_ref().map(|_| self.title.clone())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuestionChoice {
    /// The wire value returned in the elicitation `content` (`const` or `enum` entry).
    pub value: String,
    /// The human-readable label shown to the user (`title` or `enumNames`, falling back to
    /// `value`).
    pub label: String,
    pub detail: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuestionField {
    pub key: String,
    pub title: String,
    pub detail: Option<String>,
    pub choices: Vec<QuestionChoice>,
    pub allows_multiple: bool,
    /// The key a typed answer goes under, when the field takes one.
    pub other_key: Option<String>,
    /// The labels chosen before the person picks: the schema's `default` (a form's checked
    /// options, or the option an agent recommends).
    pub preselected: Vec<String>,
}

/// Questions the agent asks, as an ACP form elicitation: one or more fields, each a choice
/// among labels and, where offered, an answer of one's own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentChatQuestion {
    pub message: String,
    pub fields: Vec<QuestionField>,
}

impl AgentChatQuestion {
    /// Parses `requestedSchema` from `elicitation/create`. `None` for a form with nothing a
    /// person could answer.
    pub fn new(message: &str, schema: &Value) -> Option<Self> {
        let properties = schema.get("properties")?.as_object()?;
        let is_companion_other = |k: &str| {
            k.strip_suffix("__other")
                .or_else(|| k.strip_suffix("_other"))
                .is_some_and(|base| properties.contains_key(base))
        };
        let mut keys: Vec<&String> = properties.keys().filter(|k| !is_companion_other(k.as_str())).collect();
        // A form keeps the order its fields were sent in. Only an indexed series (`q0`, `q1`, …)
        // is put in numeric order: an agent whose JSON encoder sorts keys sends `q10` before `q2`.
        let indexes: Option<Vec<(&str, u64)>> = keys.iter().map(|k| series_index(k)).collect();
        if let Some(indexes) = indexes
            && indexes.iter().all(|(prefix, _)| *prefix == indexes[0].0)
        {
            keys.sort_by_key(|k| series_index(k).map(|(_, index)| index));
        }
        let mut fields = Vec::new();
        for key in keys {
            let property = &properties[key.as_str()];
            let is_array = property.get("type").and_then(Value::as_str) == Some("array");
            let choices = parse_choices(property, is_array);
            let other_key = [format!("{key}__other"), format!("{key}_other")]
                .into_iter()
                .find(|candidate| properties.contains_key(candidate));
            if choices.is_empty()
                && other_key.is_none()
                && property.get("type").and_then(Value::as_str) != Some("string")
            {
                continue;
            }
            let other_key = other_key.or_else(|| choices.is_empty().then(|| key.clone()));
            // A schema `default` names options by their wire value, never by their label: one
            // option's label may be another's value.
            let defaults: Vec<&str> = match property.get("default") {
                Some(Value::String(raw)) => vec![raw.as_str()],
                Some(Value::Array(values)) => values.iter().filter_map(Value::as_str).collect(),
                _ => Vec::new(),
            };
            let preselected = choices
                .iter()
                .filter(|c| defaults.contains(&c.value.as_str()))
                .map(|c| c.label.clone())
                .collect();
            fields.push(QuestionField {
                key: key.clone(),
                title: property.get("title").and_then(Value::non_empty_string).unwrap_or(message).to_owned(),
                detail: property.get("description").and_then(Value::non_empty_string).map(str::to_owned),
                choices,
                allows_multiple: is_array,
                other_key,
                preselected,
            });
        }
        if fields.is_empty() {
            return None;
        }
        Some(Self { message: message.to_owned(), fields })
    }

    /// What the agent says about the form besides its questions (a form's own text); `None`
    /// when the message is empty or only repeats a question.
    pub fn context(&self) -> Option<&str> {
        let message = self.message.trim();
        (!message.is_empty() && self.fields.iter().all(|f| f.title != message)).then_some(message)
    }

    /// The answers a new draft starts with, by question id: each field's preselected labels.
    pub fn preselected(&self) -> BTreeMap<String, Vec<String>> {
        self.fields
            .iter()
            .filter(|f| !f.preselected.is_empty())
            .map(|f| (f.key.clone(), f.preselected.clone()))
            .collect()
    }

    /// The questions as the composer asks them: the field's description as the header chip,
    /// its title as the question.
    pub fn user_input_request(&self, id: &str) -> UserInputRequest {
        UserInputRequest {
            id: id.to_owned(),
            questions: self
                .fields
                .iter()
                .map(|field| UserInputQuestion {
                    id: field.key.clone(),
                    header: field.detail.clone().unwrap_or_default(),
                    question: field.title.clone(),
                    options: field
                        .choices
                        .iter()
                        .map(|c| UserInputOption { label: c.label.clone(), description: c.detail.clone() })
                        .collect(),
                    allows_multiple: field.allows_multiple,
                    allows_other: field.other_key.is_some(),
                })
                .collect(),
            answers: None,
            dismissed: false,
        }
    }

    /// The form's content for answers by question id ([`user_input_request`]): chosen choices
    /// mapped back to their wire `value` (`const` / `enum`), or a typed answer under the field's
    /// `other_key`.
    ///
    /// [`user_input_request`]: Self::user_input_request
    pub fn content(&self, answers: &BTreeMap<String, Vec<String>>) -> Map<String, Value> {
        let mut content = Map::new();
        for field in &self.fields {
            let values = answers.get(&field.key).cloned().unwrap_or_default();
            let choice_of =
                |picked: &str| field.choices.iter().find(|c| c.label == picked || c.value == picked);
            if let Some(other_key) = &field.other_key
                && values.len() == 1
                && choice_of(&values[0]).is_none()
            {
                if *other_key != field.key && field.allows_multiple {
                    content.insert(field.key.clone(), Value::Array(Vec::new()));
                }
                content.insert(other_key.clone(), Value::String(values[0].clone()));
            } else if field.allows_multiple {
                let mapped = values
                    .into_iter()
                    .map(|v| choice_of(&v).map_or(v, |c| c.value.clone()))
                    .map(Value::String)
                    .collect();
                content.insert(field.key.clone(), Value::Array(mapped));
            } else if let Some(value) = values.into_iter().next() {
                let wire = choice_of(&value).map_or(value, |c| c.value.clone());
                content.insert(field.key.clone(), Value::String(wire));
            }
        }
        content
    }

    /// What the content answers, by question id, as the timeline shows it (wire values mapped
    /// back to their human-readable labels).
    pub fn answers(&self, content: &Map<String, Value>) -> BTreeMap<String, Vec<String>> {
        let mut answers = BTreeMap::new();
        for field in &self.fields {
            let display_of = |wire: &str| {
                field
                    .choices
                    .iter()
                    .find(|c| c.value == wire || c.label == wire)
                    .map_or_else(|| wire.to_owned(), |c| c.label.clone())
            };
            if let Some(typed) =
                field.other_key.as_ref().and_then(|k| content.get(k)).and_then(Value::non_empty_string)
            {
                answers.insert(field.key.clone(), vec![typed.to_owned()]);
            } else if let Some(value) = content.get(&field.key).and_then(Value::as_str) {
                answers.insert(field.key.clone(), vec![display_of(value)]);
            } else if let Some(values) = content.get(&field.key).and_then(Value::as_array) {
                answers.insert(
                    field.key.clone(),
                    values.iter().filter_map(Value::as_str).map(display_of).collect(),
                );
            }
        }
        answers
    }
}

/// Extracts choices from any JSON Schema / MCP / ACP elicitation enum encoding:
/// - Single-select titled: `oneOf` or `anyOf` with `{ "const", "title", "description"? }`
/// - Multi-select titled: `items.anyOf` or `items.oneOf` with `{ "const", "title", "description"? }`
/// - Single- or multi-select untitled / legacy titled: `enum` (or `items.enum`) with optional
///   parallel `enumNames`
fn parse_choices(property: &Value, is_array: bool) -> Vec<QuestionChoice> {
    let container = if is_array { property.get("items").unwrap_or(&Value::Null) } else { property };
    let titled = if is_array {
        container.get("anyOf").or_else(|| container.get("oneOf")).and_then(Value::as_array)
    } else {
        container.get("oneOf").or_else(|| container.get("anyOf")).and_then(Value::as_array)
    };
    if let Some(options) = titled {
        let choices: Vec<QuestionChoice> = options
            .iter()
            .filter_map(|option| {
                let wire = option.get("const").and_then(scalar_string);
                let title = option.get("title").and_then(Value::non_empty_string).map(str::to_owned);
                let label = title.clone().or_else(|| wire.clone())?;
                let value = wire.or(title)?;
                let detail = option
                    .get("description")
                    .and_then(Value::non_empty_string)
                    .filter(|d| *d != label)
                    .map(str::to_owned);
                Some(QuestionChoice { value, label, detail })
            })
            .collect();
        if !choices.is_empty() {
            return choices;
        }
    }
    let Some(enum_values) = container.get("enum").and_then(Value::as_array) else {
        return Vec::new();
    };
    let enum_names =
        container.get("enumNames").or_else(|| property.get("enumNames")).and_then(Value::as_array);
    enum_values
        .iter()
        .enumerate()
        .filter_map(|(index, raw)| {
            let value = scalar_string(raw)?;
            let label = enum_names
                .and_then(|names| names.get(index))
                .and_then(Value::non_empty_string)
                .map_or_else(|| value.clone(), str::to_owned);
            Some(QuestionChoice { value, label, detail: None })
        })
        .collect()
}

fn scalar_string(value: &Value) -> Option<String> {
    match value {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// A key of an indexed series split into its prefix and number (`q10` → `("q", 10)`); `None`
/// for a key that does not end in digits.
fn series_index(key: &str) -> Option<(&str, u64)> {
    let prefix = key.trim_end_matches(|c: char| c.is_ascii_digit());
    Some((prefix, key[prefix.len()..].parse().ok()?))
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ConfigOptionValue {
    pub value: String,
    pub name: String,
    /// What the value means ("Auto-detect per prompt"; a model's `provider/id`).
    pub detail: Option<String>,
}

/// One of the session settings the agent offers, such as the model, the thinking level or the
/// mode.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AgentChatConfigOption {
    pub id: String,
    pub name: String,
    pub category: Option<String>,
    pub current_value: String,
    pub values: Vec<ConfigOptionValue>,
}

impl AgentChatConfigOption {
    pub fn current_name(&self) -> &str {
        self.values.iter().find(|v| v.value == self.current_value).map_or(&self.current_value, |v| &v.name)
    }

    pub fn parse(list: Option<&Value>) -> Vec<Self> {
        let Some(list) = list.and_then(Value::as_array) else { return Vec::new() };
        list.iter()
            .filter_map(|option| {
                if option.get("type").and_then(Value::as_str) != Some("select") {
                    return None;
                }
                let id = option.get("id").and_then(Value::as_str)?;
                let current = option.get("currentValue").and_then(Value::as_str)?;
                let values = option
                    .get("options")
                    .and_then(Value::as_array)
                    .map(|values| {
                        values
                            .iter()
                            .filter_map(|value| {
                                let raw = value.get("value").and_then(Value::as_str)?;
                                Some(ConfigOptionValue {
                                    value: raw.to_owned(),
                                    name: value
                                        .get("name")
                                        .and_then(Value::non_empty_string)
                                        .unwrap_or(raw)
                                        .to_owned(),
                                    detail: value
                                        .get("description")
                                        .and_then(Value::non_empty_string)
                                        .map(str::to_owned),
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                Some(Self {
                    id: id.to_owned(),
                    name: option.get("name").and_then(Value::as_str).unwrap_or(id).to_owned(),
                    category: option.get("category").and_then(Value::as_str).map(str::to_owned),
                    current_value: current.to_owned(),
                    values,
                })
            })
            .collect()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlanEntryStatus {
    Pending,
    InProgress,
    Completed,
}

/// One step of the plan the agent keeps for the current task.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentChatPlanEntry {
    pub content: String,
    pub status: PlanEntryStatus,
}

/// A `/` command the agent offers (`available_commands_update`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentChatCommand {
    pub name: String,
    pub description: Option<String>,
    /// What the command takes after its name.
    pub hint: Option<String>,
}

impl AgentChatCommand {
    /// What choosing it types: the command and a space for its input.
    pub fn insert_text(&self) -> String {
        format!("/{} ", self.name)
    }

    pub fn parse(list: Option<&Value>) -> Vec<Self> {
        let Some(list) = list.and_then(Value::as_array) else { return Vec::new() };
        list.iter()
            .filter_map(|command| {
                let name = command.get("name").and_then(Value::non_empty_string)?;
                Some(Self {
                    name: name.strip_prefix('/').unwrap_or(name).to_owned(),
                    description: command
                        .get("description")
                        .and_then(Value::non_empty_string)
                        .map(str::to_owned),
                    hint: command
                        .get("input")
                        .and_then(|i| i.get("hint"))
                        .and_then(Value::non_empty_string)
                        .map(str::to_owned),
                })
            })
            .collect()
    }
}

/// What the session tells the tab that hosts it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentChatEvent {
    /// The status the sidebar, headers and dashboard show. `notify` asks for attention unless
    /// the person is looking at the chat.
    Status {
        status: AgentStatus,
        waiting_reason: Option<AgentWaitingReason>,
        notify: bool,
        message: Option<String>,
    },
    /// The agent's id for this conversation, for resuming it after a restart.
    Conversation {
        id: String,
        cwd: String,
    },
    Title(String),
    /// The model, thinking level and permissions the conversation is on now, as (option id, value), for
    /// going back to them after a restart ([`AgentChatSession::set_kept_options`]).
    Settings(Vec<(String, String)>),
    /// The model and thinking level the person changed the conversation to, as (option id,
    /// value), for new chats to start with. Never the agent's defaults or opening options.
    Picked(Vec<(String, String)>),
}

impl AgentChatEvent {
    pub fn status(status: AgentStatus) -> Self {
        Self::Status { status, waiting_reason: None, notify: false, message: None }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChatPhase {
    Starting,
    Ready,
    Working,
    /// The agent's process ended; the text explains an unexpected end.
    Stopped(Option<String>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChatInteraction {
    Permission(AgentChatPermission),
    Question(AgentChatQuestion),
}

/// The agent's account ran out: the turn ended and queued messages wait.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatUsageLimit {
    /// When the account can run again, when the agent said so.
    pub resets_at: Option<Date>,
    /// The person asked for the turn to go on by itself once the limit has reset.
    pub resumes: bool,
}

/// What going back to an earlier message can do, as the agent's `initialize` reported it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RewindSupport {
    /// The agent can also put back the files its tools changed since.
    pub files: bool,
}

/// What a turn that goes on after a usage limit says to the agent.
const LIMIT_CONTINUATION: &str = "Continue where you left off.";
/// How long after the reported reset a turn goes on by itself: the account's clock and this
/// computer's may differ a little.
const LIMIT_RESET_MARGIN: chrono::TimeDelta = chrono::TimeDelta::seconds(20);

/// What a request this session sent is for.
#[derive(Clone, Debug)]
enum Pending {
    Initialize {
        resuming: Option<String>,
    },
    Load {
        conversation_id: String,
    },
    New,
    Prompt,
    /// A message sent into the running turn: the steer it shows as, and its text.
    Steering {
        steer_id: Option<String>,
        text: String,
    },
    SetConfig {
        id: String,
    },
    /// Going back to before `turn_id`.
    Rewind {
        turn_id: String,
    },
}

/// A request from the agent the person answers, and the turn item it shows as.
struct InteractionRequest {
    interaction: ChatInteraction,
    /// The peer that asked, and its request id.
    peer_id: u64,
    id: Value,
    reason: AgentWaitingReason,
    message: Option<String>,
    item: InteractionItem,
}

enum InteractionItem {
    Approval(ApprovalRequest),
    UserInput(UserInputRequest),
}

impl ChatInteraction {
    /// The answer to the request when nobody answered it.
    fn cancelled_reply(&self) -> Value {
        match self {
            Self::Permission(_) => json!({"outcome": {"outcome": "cancelled"}}),
            Self::Question(_) => json!({"action": "cancel"}),
        }
    }
}

type MakePeer = Box<dyn FnMut(&AgentChatLaunch) -> Box<dyn JsonRpcPeer>>;
type EventCallback = Box<dyn FnMut(&AgentChatEvent)>;
type Waker = crate::rpc::WakerSlot;

/// One conversation with an agent over the Agent Client Protocol: starts its server, opens or
/// reloads the session, sends prompts, and keeps what the chat tab shows — the turns, what the
/// agent is waiting on, the plan, the commands and the settings it offers.
///
/// The session lives on its owner's thread (the UI's). Its agent's messages queue up on a
/// channel; the waker set with [`set_waker`](Self::set_waker) runs (on a background thread)
/// whenever one arrives, and the owner then calls [`process_events`](Self::process_events),
/// which applies them and calls `on_change` / `on_event`. The Swift session did the same on the
/// main actor with `async` requests.
pub struct AgentChatSession {
    pub launch: AgentChatLaunch,
    phase: ChatPhase,
    builder: AcpTurnBuilder,
    interaction: Option<ChatInteraction>,
    config_options: Vec<AgentChatConfigOption>,
    /// True while `config_options` holds cached options seeded before `session/new` responded.
    config_options_seeded: bool,
    plan: Vec<AgentChatPlanEntry>,
    /// Messages waiting for the running turn, oldest first.
    queue: Vec<UserMessage>,
    /// Settings to apply once the conversation opens, before its first prompt goes out, as
    /// (option id, value) in order.
    opening_options: VecDeque<(String, String)>,
    /// The opening option that is with the agent; prompts wait for its answer. An agent that
    /// goes away first leaves it for the next conversation ([`Self::retire_opening_option`]).
    opening_in_flight: Option<(String, String)>,
    /// The model, thinking level and permissions the conversation is on, as (option id, value), model first.
    /// Agents reopen a conversation on their defaults, so every start applies these again.
    kept_options: Vec<(String, String)>,
    /// Once the person picked a model or thinking level: what was last reported for new chats
    /// (empty until the agent answered the pick).
    picked_options: Option<Vec<(String, String)>>,
    /// Opening handoff context prepended to the first wire prompt when this session continues a
    /// conversation from another agent. Consumed once sent; never shown in the visible user bubble.
    handoff_context: Option<String>,
    /// The `/` commands the agent offers.
    commands: Vec<AgentChatCommand>,
    commands_version: u64,
    /// Context tokens in use and the window's size, after the last turn.
    context_usage: Option<(i64, i64)>,
    session_id: Option<String>,
    supports_steering: bool,
    rewind_support: Option<RewindSupport>,
    /// A request to go back is with the agent; prompts wait for its answer.
    rewinding: bool,
    /// A message was sent while going back; it goes out after the answer.
    sent_while_rewinding: bool,
    /// The message the conversation went back to, for the composer to take.
    rewound_prompt: Option<String>,
    /// The turn whose prompt carried the handoff context, and that context: going back past it
    /// sends the context again.
    handoff_sent: Option<(String, String)>,
    /// The queued message the person is editing; the queue does not move past it.
    editing_queued: Option<String>,
    /// The queue would have moved on, but its next message was being edited.
    queue_waits_for_edit: bool,
    usage_limit: Option<ChatUsageLimit>,
    /// The agent said the running turn hit a usage limit, and when that resets.
    limit_report: Option<Option<Date>>,
    /// The running turn went on by itself after a limit: a new one is waited for as well.
    resumed_by_itself: bool,
    turn_started_at: Option<Date>,

    on_change: Option<Box<dyn FnMut()>>,
    on_event: Option<EventCallback>,

    make_peer: MakePeer,
    peer: Option<(u64, Box<dyn JsonRpcPeer>)>,
    /// Processes this session ended that have not exited yet.
    retiring: HashMap<u64, Box<dyn JsonRpcPeer>>,
    /// A start waiting for retiring processes to exit: the conversation to open.
    pending_start: Option<Option<String>>,
    pending: HashMap<(u64, u64), Pending>,
    /// The agent's request on screen: which peer asked, and its request id.
    interaction_reply: Option<(u64, Value)>,
    /// The turn item of the approval or question on screen.
    interaction_item_id: Option<String>,
    /// Requests the agent made while another was on screen, oldest first. Agents running tools
    /// in parallel ask more than one at a time; each waits its turn for the person's answer.
    queued_interactions: VecDeque<InteractionRequest>,
    /// The "Compacting context…" notice while omp compacts, which its end rewrites.
    compaction_notice: Option<String>,
    /// Why the conversation could not open. The process is then ended, and its exit reports
    /// this instead of the signal that ended it.
    open_failure: Option<String>,
    next_local_id: u64,
    next_peer_id: u64,

    events: Receiver<(u64, PeerEvent)>,
    sender: Sender<(u64, PeerEvent)>,
    waker: Waker,
}

impl AgentChatSession {
    /// A session that runs `launch` as a real process.
    pub fn new(launch: AgentChatLaunch) -> Self {
        Self::with_peer_factory(launch, Box::new(|launch: &AgentChatLaunch| launch.make_peer()))
    }

    /// A session whose agent `make_peer` provides (tests stand in a fake agent).
    pub fn with_peer_factory(launch: AgentChatLaunch, make_peer: MakePeer) -> Self {
        let builder = AcpTurnBuilder::new(Some(launch.working_directory()), launch.tool_style);
        let (sender, events) = mpsc::channel();
        Self {
            launch,
            // Stopped until `start`, which a tab stopped before a relaunch skips.
            phase: ChatPhase::Stopped(None),
            builder,
            interaction: None,
            config_options: Vec::new(),
            config_options_seeded: false,
            plan: Vec::new(),
            queue: Vec::new(),
            opening_options: VecDeque::new(),
            opening_in_flight: None,
            kept_options: Vec::new(),
            picked_options: None,
            handoff_context: None,
            commands: Vec::new(),
            commands_version: 0,
            context_usage: None,
            session_id: None,
            supports_steering: false,
            rewind_support: None,
            rewinding: false,
            sent_while_rewinding: false,
            rewound_prompt: None,
            handoff_sent: None,
            editing_queued: None,
            queue_waits_for_edit: false,
            usage_limit: None,
            limit_report: None,
            resumed_by_itself: false,
            turn_started_at: None,
            on_change: None,
            on_event: None,
            make_peer,
            peer: None,
            retiring: HashMap::new(),
            pending_start: None,
            pending: HashMap::new(),
            interaction_reply: None,
            interaction_item_id: None,
            queued_interactions: VecDeque::new(),
            compaction_notice: None,
            open_failure: None,
            next_local_id: 1,
            next_peer_id: 1,
            events,
            sender,
            waker: Arc::new(Mutex::new(None)),
        }
    }

    /// Called whenever the view should re-read the session.
    pub fn set_on_change(&mut self, callback: impl FnMut() + 'static) {
        self.on_change = Some(Box::new(callback));
    }

    pub fn set_on_event(&mut self, callback: impl FnMut(&AgentChatEvent) + 'static) {
        self.on_event = Some(Box::new(callback));
    }

    /// Runs on a background thread whenever the agent said something; the owner then calls
    /// [`process_events`](Self::process_events) on its own thread.
    pub fn set_waker(&mut self, waker: impl Fn() + Send + Sync + 'static) {
        if let Ok(mut slot) = self.waker.lock() {
            *slot = Some(Arc::new(waker));
        }
    }

    // MARK: - State

    pub fn phase(&self) -> &ChatPhase {
        &self.phase
    }

    pub fn builder(&self) -> &AcpTurnBuilder {
        &self.builder
    }

    pub fn interaction(&self) -> Option<&ChatInteraction> {
        self.interaction.as_ref()
    }

    pub fn config_options(&self) -> &[AgentChatConfigOption] {
        &self.config_options
    }

    /// Pre-populates the session's config options from a prior session's cache so the composer
    /// can render interactive model, effort, and permission chips immediately while the agent
    /// is still starting. Replaced once the live server reports its own `configOptions`.
    pub fn seed_config_options(&mut self, options: Vec<AgentChatConfigOption>) {
        if !self.config_options.is_empty() || options.is_empty() {
            return;
        }
        self.config_options = options;
        self.config_options_seeded = true;
        self.show_opening_options_in_seed();
    }

    /// Shows the choices waiting in `opening_options` as current in the seeded options.
    fn show_opening_options_in_seed(&mut self) {
        if !self.config_options_seeded {
            return;
        }
        for (id, value) in &self.opening_options {
            if let Some(option) = self.config_options.iter_mut().find(|o| &o.id == id)
                && option.values.iter().any(|v| &v.value == value)
            {
                option.current_value = value.clone();
            }
        }
    }

    pub fn plan(&self) -> &[AgentChatPlanEntry] {
        &self.plan
    }

    pub fn commands(&self) -> &[AgentChatCommand] {
        &self.commands
    }

    pub fn commands_version(&self) -> u64 {
        self.commands_version
    }

    /// Context tokens in use and the window's size, after the last turn.
    pub fn context_usage(&self) -> Option<(i64, i64)> {
        self.context_usage
    }

    pub fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    pub fn supports_steering(&self) -> bool {
        self.supports_steering
    }

    /// What going back to an earlier message can do; `None` when the agent cannot go back.
    pub fn rewind_support(&self) -> Option<RewindSupport> {
        self.rewind_support
    }

    /// Whether the conversation can go back to before `turn_id` right now.
    pub fn can_rewind_to(&self, turn_id: &str) -> bool {
        self.rewind_support.is_some()
            && self.phase == ChatPhase::Ready
            && !self.rewinding
            && self.interaction.is_none()
            && self.opening_in_flight.is_none()
            && self.builder.prompt_id(turn_id).is_some()
    }

    /// The usage limit that ended the last turn, until the next one starts.
    pub fn usage_limit(&self) -> Option<&ChatUsageLimit> {
        self.usage_limit.as_ref()
    }

    /// The queued message being edited.
    pub fn editing_queued(&self) -> Option<&str> {
        self.editing_queued.as_deref()
    }

    pub fn turn_started_at(&self) -> Option<Date> {
        self.turn_started_at
    }

    /// The conversation as the chat shows it, queued messages included.
    pub fn thread(&self) -> ChatThread {
        let mut thread = self.builder.thread().clone();
        thread.queue.clone_from(&self.queue);
        thread
    }

    /// Borrow the queue alongside the builder's thread without copying chat history.
    pub fn queued_messages(&self) -> &[UserMessage] {
        &self.queue
    }

    pub fn queued_prompts(&self) -> Vec<String> {
        self.queue.iter().map(|m| m.text.clone()).collect()
    }

    /// The agent offers `/compact` and nothing runs: the context can be compacted.
    pub fn can_compact(&self) -> bool {
        self.phase == ChatPhase::Ready
            && self.interaction.is_none()
            && self.commands.iter().any(|c| c.name == "compact")
    }

    pub fn is_running(&self) -> bool {
        !matches!(self.phase, ChatPhase::Stopped(_))
    }

    // MARK: - Events

    /// Applies everything the agent said since the last call. Returns whether anything arrived.
    pub fn process_events(&mut self) -> bool {
        let mut any = false;
        while let Ok((peer_id, event)) = self.events.try_recv() {
            any = true;
            self.handle(peer_id, event);
        }
        any
    }

    /// Drain a bounded amount of work on the UI thread. True asks the caller
    /// to yield and schedule another pass, even if no new events arrive.
    pub fn process_event_batch(&mut self) -> bool {
        let start = Instant::now();
        for _ in 0..128 {
            let Ok((peer_id, event)) = self.events.try_recv() else { return false };
            self.handle(peer_id, event);
            if start.elapsed() >= Duration::from_millis(3) {
                return true;
            }
        }
        true
    }

    /// Waits up to `timeout` for the agent to say something, then applies it and whatever else
    /// arrived. Returns whether anything arrived.
    pub fn wait_and_process_events(&mut self, timeout: Duration) -> bool {
        match self.events.recv_timeout(timeout) {
            Ok((peer_id, event)) => {
                self.handle(peer_id, event);
                self.process_events();
                true
            }
            Err(_) => false,
        }
    }

    fn handle(&mut self, peer_id: u64, event: PeerEvent) {
        let current = self.peer.as_ref().is_some_and(|(id, _)| *id == peer_id);
        match event {
            PeerEvent::Exit { status, stderr } => {
                if self.retiring.remove(&peer_id).is_some() {
                    self.launch_if_retired();
                } else if current {
                    self.did_exit(status, &stderr);
                }
            }
            PeerEvent::Response { id, result } => {
                let Some(pending) = self.pending.remove(&(peer_id, id)) else { return };
                if current {
                    self.handle_response(pending, result);
                }
            }
            PeerEvent::Notification { method, params } => {
                if current {
                    self.handle_notification(&method, &params);
                }
            }
            PeerEvent::Request { id, method, params } => {
                if current {
                    self.handle_request(peer_id, id, &method, &params);
                } else if let Some(peer) = self.retiring.get_mut(&peer_id) {
                    peer.reply(id, Err(JsonRpcError::new(JsonRpcError::INTERNAL_ERROR, "Session closed")));
                }
            }
        }
    }

    // MARK: - Lifecycle

    /// Starts the agent and opens `conversation_id` when given, else a new conversation. Waits
    /// first for every process this session ended to exit: one may still hold the
    /// conversation, and a load it blocks would open a new one instead.
    pub fn start(&mut self, resuming: Option<&str>) {
        self.phase = ChatPhase::Starting;
        self.open_failure = None;
        self.usage_limit = None;
        self.rewinding = false;
        self.report(AgentChatEvent::status(AgentStatus::Starting));
        self.changed();
        // A start while an agent still runs replaces it: that process is asked to end and
        // retired, so its requests get "Session closed" and the new one waits for it to exit.
        if let Some((peer_id, mut peer)) = self.peer.take() {
            peer.terminate();
            self.pending.retain(|(id, _), _| *id != peer_id);
            if !peer.has_exited() {
                self.retiring.insert(peer_id, peer);
            }
            // Its `session/load` answer will never be read: the replay ends here.
            self.builder.set_replaying(false);
        }
        self.retire_opening_option();
        self.requeue_kept_options();
        self.retiring.retain(|_, peer| !peer.has_exited());
        // A stop or another start while waiting wins.
        self.pending_start = Some(resuming.map(str::to_owned));
        self.launch_if_retired();
    }

    fn launch_if_retired(&mut self) {
        if !self.retiring.is_empty() {
            return;
        }
        if let Some(resuming) = self.pending_start.take() {
            self.launch_peer(resuming);
        }
    }

    fn launch_peer(&mut self, resuming: Option<String>) {
        let peer_id = self.next_peer_id;
        self.next_peer_id += 1;
        let mut peer = (self.make_peer)(&self.launch);
        // The sink reads the session's waker slot on every delivery, so a waker set later is used.
        let started = peer.start(PeerSink::with_waker(peer_id, self.sender.clone(), Arc::clone(&self.waker)));
        self.peer = Some((peer_id, peer));
        if let Err(error) = started {
            self.did_exit(-1, &error.to_string());
            return;
        }
        let params = json!({
            "protocolVersion": 1,
            "clientCapabilities": {
                "fs": {"readTextFile": false, "writeTextFile": false},
                "terminal": false,
                // Lets the agent ask questions (omp's `ask` tool) and have a plan approved
                // instead of auto-approving it.
                "elicitation": {"form": {}},
            },
            "clientInfo": {"name": "soprano", "title": "Soprano", "version": soprano_platform::identity::app_version()},
        });
        self.send_request("initialize", params, Pending::Initialize { resuming });
    }

    /// Ends the agent's process. The conversation stays on disk.
    pub fn stop(&mut self) {
        self.shutdown();
        self.report(AgentChatEvent::status(AgentStatus::Stopped));
        self.changed();
    }

    /// Starts the agent again on the same conversation, or on `fallback` when this session
    /// never opened one. Reports no stop in between: the tab is already starting.
    pub fn restart(&mut self, fallback: Option<&str>) {
        let conversation_id = self.session_id.clone().or_else(|| fallback.map(str::to_owned));
        self.shutdown();
        self.builder = AcpTurnBuilder::new(Some(self.launch.working_directory()), self.launch.tool_style);
        self.plan.clear();
        self.commands.clear();
        self.commands_version = self.commands_version.wrapping_add(1);
        self.context_usage = None;
        self.compaction_notice = None;
        self.start(conversation_id.as_deref());
    }

    /// Whether a restart for another account interrupts nothing: no turn, question or way back
    /// is under way, and no message waits for something other than a usage limit.
    pub fn can_switch_account(&self) -> bool {
        self.phase == ChatPhase::Ready
            && self.interaction.is_none()
            && !self.rewinding
            && (self.queue.is_empty() || self.usage_limit.is_some())
    }

    /// [`restart`](Self::restart) after the agent's account changed. Messages a usage limit held
    /// go out on the new account, and so does a turn that was to go on after the reset: the
    /// limit was the old account's.
    pub fn restart_on_new_account(&mut self, fallback: Option<&str>) {
        let resumes = self.usage_limit.as_ref().is_some_and(|limit| limit.resumes);
        self.restart(fallback);
        if resumes {
            let id = self.local_id("queued");
            self.queue.insert(0, UserMessage::new(id, LIMIT_CONTINUATION, Some(now())));
            self.changed();
        }
    }

    /// Ends the process and whatever it was doing; later messages from it are ignored. An
    /// unanswered request dies with the process, which the next `start` waits for.
    fn shutdown(&mut self) {
        self.pending_start = None;
        self.retire_opening_option();
        if let Some((peer_id, mut peer)) = self.peer.take() {
            peer.terminate();
            // Keeps the peer until its process is gone, across any number of stops and restarts.
            if !peer.has_exited() {
                self.retiring.insert(peer_id, peer);
            }
        }
        self.interaction = None;
        self.interaction_reply = None;
        self.interaction_item_id = None;
        self.queued_interactions.clear();
        self.rewinding = false;
        self.usage_limit = None;
        self.limit_report = None;
        self.resumed_by_itself = false;
        // A conversation still reopening never gets its `session/load` answer, which ends the
        // replay: its last turn would show as running forever.
        self.builder.set_replaying(false);
        if self.turn_started_at.take().is_some() {
            self.builder.finish_turn(Some("cancelled"), None, now());
        }
        self.builder.release_tool_payloads();
        self.phase = ChatPhase::Stopped(None);
    }

    fn handle_response(&mut self, pending: Pending, result: Result<Value, JsonRpcError>) {
        match pending {
            Pending::Initialize { resuming } => match result {
                Ok(initialized) => {
                    self.supports_steering = initialized
                        .get("_meta")
                        .and_then(|m| m.get("steering"))
                        .and_then(|s| s.get("supported"))
                        .and_then(Value::as_bool)
                        == Some(true);
                    self.rewind_support = initialized
                        .pointer("/_meta/rewind")
                        .filter(|rewind| rewind.get("supported").and_then(Value::as_bool) == Some(true))
                        .map(|rewind| RewindSupport {
                            files: rewind.get("files").and_then(Value::as_bool) == Some(true),
                        });
                    let can_load = initialized
                        .get("agentCapabilities")
                        .and_then(|c| c.get("loadSession"))
                        .and_then(Value::as_bool)
                        == Some(true);
                    match resuming {
                        Some(conversation_id) if can_load => {
                            self.builder.set_replaying(true);
                            let params = json!({"sessionId": conversation_id, "cwd": self.launch.working_directory(), "mcpServers": self.launch.mcp_servers});
                            self.send_request("session/load", params, Pending::Load { conversation_id });
                        }
                        Some(_) => {
                            self.abort_queued_on_resume_failure(
                                "this agent does not support resuming sessions",
                            );
                            self.request_new_session();
                        }
                        None => self.request_new_session(),
                    }
                }
                Err(error) => self.open_failed(&error),
            },
            Pending::Load { conversation_id } => match result {
                Ok(opened) => {
                    self.session_id = Some(conversation_id);
                    self.builder.set_replaying(false);
                    self.finish_open(&opened);
                }
                Err(error) if error.is_closed() => self.builder.set_replaying(false),
                Err(error) => {
                    self.abort_queued_on_resume_failure(&error.message);
                    self.builder.set_replaying(false);
                    self.request_new_session();
                }
            },
            Pending::New => match result {
                Ok(created) => match created.get("sessionId").and_then(Value::as_str) {
                    Some(id) => {
                        self.session_id = Some(id.to_owned());
                        self.finish_open(&created);
                    }
                    None => self.open_failed(&JsonRpcError::new(
                        JsonRpcError::INTERNAL_ERROR,
                        "The agent returned no session.",
                    )),
                },
                Err(error) => self.open_failed(&error),
            },
            Pending::Prompt => self.finish_turn(result),
            Pending::Steering { steer_id, text } => match result {
                // The agent answers a steer it cannot place in the running turn (nothing of
                // this client's runs, the turn is ending) without an error and expects an
                // ordinary prompt: the message waits its turn instead of showing as delivered.
                Ok(result)
                    if matches!(
                        result.get("outcome").and_then(Value::as_str),
                        Some("promptRequired" | "failed")
                    ) =>
                {
                    if let Some(steer_id) = steer_id {
                        self.builder.remove_steer(&steer_id);
                    }
                    self.changed();
                    self.send(&text);
                }
                // The message never reached the turn: it waits for the next one instead.
                Err(error) if !error.is_closed() => {
                    if let Some(steer_id) = steer_id {
                        self.builder.remove_steer(&steer_id);
                    }
                    self.builder.add_notice(
                        &format!("Could not steer the agent: {}", error.message),
                        true,
                        None,
                    );
                    self.changed();
                    self.send(&text);
                }
                _ => {}
            },
            Pending::Rewind { turn_id } => self.finish_rewind(&turn_id, result),
            Pending::SetConfig { id } => {
                match result {
                    Ok(result) => {
                        let options = AgentChatConfigOption::parse(result.get("configOptions"));
                        if !options.is_empty() {
                            self.config_options = options;
                            self.config_options_seeded = false;
                        }
                        self.changed();
                    }
                    Err(error) if error.is_closed() => return,
                    Err(error) => {
                        self.builder.add_notice(
                            &format!("Could not change {id}: {}", error.message),
                            true,
                            None,
                        );
                        self.changed();
                    }
                }
                if self.opening_in_flight.as_ref().is_some_and(|(option, _)| *option == id) {
                    self.opening_in_flight = None;
                    self.apply_opening_options();
                }
                self.keep_options();
            }
        }
    }

    fn abort_queued_on_resume_failure(&mut self, reason: &str) {
        self.editing_queued = None;
        if !self.queue.is_empty() {
            let unsent: Vec<String> = self.queue.drain(..).map(|msg| msg.text).collect();
            self.builder.add_notice(
                &format!(
                    "Could not reopen the conversation ({reason}). Queued reply was not sent into a new session: {}",
                    unsent.join("\n")
                ),
                true,
                None,
            );
        } else {
            self.builder.add_notice(&format!("Could not reopen the conversation: {reason}"), true, None);
        }
        self.changed();
    }

    fn request_new_session(&mut self) {
        let params = json!({"cwd": self.launch.working_directory(), "mcpServers": self.launch.mcp_servers});
        self.send_request("session/new", params, Pending::New);
    }

    fn finish_open(&mut self, opened: &Value) {
        let parsed = AgentChatConfigOption::parse(opened.get("configOptions"));
        if !parsed.is_empty() || !self.config_options_seeded {
            self.config_options = parsed;
            self.config_options_seeded = false;
        }
        if let Some(id) = self.session_id.clone() {
            self.report(AgentChatEvent::Conversation { id, cwd: self.launch.working_directory() });
        }
        self.phase = ChatPhase::Ready;
        self.keep_options();
        self.report(AgentChatEvent::status(AgentStatus::Idle));
        self.apply_opening_options();
        self.changed();
    }

    fn open_failed(&mut self, error: &JsonRpcError) {
        if error.is_closed() {
            return;
        }
        self.builder.set_replaying(false);
        let message = format!("The agent could not start a conversation: {}", error.message);
        self.builder.add_notice(&message, true, None);
        self.open_failure = Some(message);
        if let Some((_, peer)) = self.peer.as_mut() {
            peer.terminate();
        }
    }

    fn did_exit(&mut self, status: i32, stderr: &str) {
        // The process is gone: nothing to wait for.
        if let Some((peer_id, _)) = &self.peer {
            let peer_id = *peer_id;
            self.pending.retain(|(id, _), _| *id != peer_id);
        }
        self.peer = None;
        // A conversation that could not open was ended on purpose: the timeline already says
        // why, and the signal that ended the process says nothing.
        let open_failure = self.open_failure.take();
        let failed = status != 0 || open_failure.is_some();
        let reason = open_failure.clone().unwrap_or_else(|| {
            if status == 0 {
                return "The agent exited.".to_owned();
            }
            let lines: Vec<&str> = stderr.split('\n').filter(|l| !l.is_empty()).collect();
            let last_lines = lines[lines.len().saturating_sub(6)..].join("\n");
            if last_lines.is_empty() {
                format!("The agent exited with status {status}.")
            } else {
                format!("The agent exited with status {status}:\n{last_lines}")
            }
        });
        if self.turn_started_at.take().is_some() {
            // The turn failed with the exit; `shutdown` would end it as if the person stopped it.
            self.builder.finish_turn(None, Some(&reason), now());
        } else if open_failure.is_none() {
            self.builder.add_notice(&reason, failed, Some(now()));
        }
        self.shutdown();
        self.phase = ChatPhase::Stopped(failed.then(|| reason.clone()));
        self.report(AgentChatEvent::Status {
            status: if failed { AgentStatus::Error } else { AgentStatus::Stopped },
            waiting_reason: None,
            notify: failed,
            message: Some(reason),
        });
        self.changed();
    }

    // MARK: - Prompts

    /// Context prepended to the wire text of the next prompt sent to this session (used when
    /// continuing a conversation handed off from another agent). Consumed on first prompt; the
    /// visible user bubble keeps only what the person typed.
    pub fn set_handoff_context(&mut self, context: Option<String>) {
        self.handoff_context = context.filter(|c| !c.trim().is_empty());
    }

    /// Sends `text`, or queues it while a turn runs; it goes out when the turn ends. False when
    /// the agent is not running.
    pub fn send(&mut self, text: &str) -> bool {
        let text = text.trim();
        if text.is_empty() || !self.is_running() {
            return false;
        }
        if self.phase != ChatPhase::Ready
            || self.interaction.is_some()
            || self.opening_in_flight.is_some()
            || self.rewinding
        {
            self.sent_while_rewinding |= self.rewinding;
            let id = self.local_id("queued");
            self.queue.push(UserMessage::new(id, text, Some(now())));
            self.changed();
            return true;
        }
        self.prompt(text);
        true
    }

    /// Sends `text` into the running turn, which the agent reads before its next step. Falls
    /// back to [`send`](Self::send) when nothing runs or the agent cannot be steered.
    pub fn steer(&mut self, text: &str) -> bool {
        let text = text.trim();
        if text.is_empty() || !self.is_running() {
            return false;
        }
        let Some(session_id) = self
            .session_id
            .clone()
            .filter(|_| self.phase == ChatPhase::Working && self.supports_steering && self.peer.is_some())
        else {
            return self.send(text);
        };
        let steer_id = self.builder.add_steer(text, now());
        self.changed();
        let params = json!({"sessionId": session_id, "prompt": [{"type": "text", "text": text}]});
        self.send_request("_session/steering", params, Pending::Steering { steer_id, text: text.to_owned() });
        true
    }

    /// A message the person typed while the agent waits on them: with an approval pending, it
    /// declines it and goes into the turn the agent continues (as the composer's Return does);
    /// otherwise it is [`send`](Self::send). False when it could not be sent.
    pub fn reply(&mut self, text: &str) -> bool {
        if text.trim().is_empty() || !self.is_running() {
            return false;
        }
        let decline = match &self.interaction {
            Some(ChatInteraction::Permission(permission)) => permission.options.decline_option().cloned(),
            _ => None,
        };
        match decline {
            Some(decline) => {
                self.choose_permission_option(&decline.id);
                self.steer(text)
            }
            None => self.send(text),
        }
    }

    /// Drops a queued prompt before it is sent.
    pub fn remove_queued_prompt_at(&mut self, index: usize) {
        if index < self.queue.len() {
            let removed = self.queue.remove(index);
            if self.editing_queued.as_ref() == Some(&removed.id) {
                self.end_queued_edit();
            }
            self.changed();
        }
    }

    /// Replaces a queued prompt's text in place; an empty text removes it.
    pub fn replace_queued_prompt_at(&mut self, index: usize, text: &str) -> bool {
        if index >= self.queue.len() {
            return false;
        }
        let trimmed = text.trim();
        if trimmed.is_empty() {
            self.remove_queued_prompt_at(index);
            return true;
        }
        self.queue[index].text = trimmed.to_owned();
        self.changed();
        true
    }

    /// Starts editing a queued message: returns its text, and the queue waits at it until
    /// [`finish_queued_edit`](Self::finish_queued_edit) or
    /// [`cancel_queued_edit`](Self::cancel_queued_edit). `None` when it already went out.
    pub fn edit_queued_prompt(&mut self, id: &str) -> Option<String> {
        let text = self.queue.iter().find(|m| m.id == id)?.text.clone();
        self.editing_queued = Some(id.to_owned());
        self.changed();
        Some(text)
    }

    /// Replaces the edited message where it waits; an empty text removes it.
    pub fn finish_queued_edit(&mut self, text: &str) {
        let Some(id) = self.editing_queued.clone() else { return };
        let text = text.trim();
        if text.is_empty() {
            self.remove_queued_prompt(&id);
            return;
        }
        if let Some(message) = self.queue.iter_mut().find(|m| m.id == id) {
            message.text = text.to_owned();
        }
        self.end_queued_edit();
        self.changed();
    }

    /// Leaves the edited message as it was.
    pub fn cancel_queued_edit(&mut self) {
        if self.editing_queued.is_some() {
            self.end_queued_edit();
            self.changed();
        }
    }

    /// The queue moves on when the edit was all it waited for.
    fn end_queued_edit(&mut self) {
        self.editing_queued = None;
        if std::mem::take(&mut self.queue_waits_for_edit) {
            self.send_next_queued_prompt();
        }
    }

    pub fn remove_queued_prompt(&mut self, id: &str) {
        if let Some(index) = self.queue.iter().position(|m| m.id == id) {
            self.remove_queued_prompt_at(index);
        }
    }

    /// Steers a queued prompt into the running turn instead of waiting.
    pub fn send_queued_prompt_now(&mut self, id: &str) {
        if self.phase != ChatPhase::Working || !self.supports_steering {
            return;
        }
        if self.editing_queued.as_deref() == Some(id) {
            return;
        }
        let Some(index) = self.queue.iter().position(|m| m.id == id) else { return };
        let message = self.queue.remove(index);
        self.steer(&message.text);
    }

    // MARK: - Going back

    /// Takes the conversation back to before `turn_id`'s message; with `restore_files`, the
    /// agent first puts back the files its tools changed since. The message is then
    /// [`take_rewound_prompt`](Self::take_rewound_prompt)'s. False when that cannot be done now.
    pub fn rewind_to(&mut self, turn_id: &str, restore_files: bool) -> bool {
        if !self.can_rewind_to(turn_id) || self.peer.is_none() {
            return false;
        }
        let Some(session_id) = self.session_id.clone() else { return false };
        let turns = &self.builder.thread().turns;
        let Some(index) = turns.iter().position(|turn| turn.id == turn_id) else { return false };
        // Newest first: an agent that only drops its last message goes back one at a time.
        let prompt_ids: Vec<&str> =
            turns[index..].iter().rev().filter_map(|turn| self.builder.prompt_id(&turn.id)).collect();
        let params = json!({
            "sessionId": session_id,
            "promptIds": prompt_ids,
            "restoreFiles": restore_files && self.rewind_support.is_some_and(|support| support.files),
        });
        self.rewinding = true;
        self.changed();
        self.send_request("_session/rewind", params, Pending::Rewind { turn_id: turn_id.to_owned() });
        true
    }

    /// The message the conversation went back to, once.
    pub fn take_rewound_prompt(&mut self) -> Option<String> {
        self.rewound_prompt.take()
    }

    fn finish_rewind(&mut self, turn_id: &str, result: Result<Value, JsonRpcError>) {
        self.rewinding = false;
        if result.as_ref().is_err_and(JsonRpcError::is_closed) {
            return;
        }
        let (rewound_to, error, files_restored) = match &result {
            Ok(outcome) => (
                outcome.get("rewoundTo").and_then(Value::as_str),
                outcome.get("error").and_then(Value::non_empty_string).map(str::to_owned),
                outcome.get("filesRestored").and_then(Value::as_bool) == Some(true),
            ),
            Err(error) => (None, Some(error.message.clone()), false),
        };
        // The agent may stop on the way: the chat then shows what the agent still knows.
        let reached = rewound_to.and_then(|prompt_id| {
            let turns = &self.builder.thread().turns;
            turns
                .iter()
                .find(|turn| self.builder.prompt_id(&turn.id) == Some(prompt_id))
                .map(|turn| turn.id.clone())
        });
        if let Some(reached) = &reached {
            let removed = self.builder.rewind_to(reached);
            if let Some((carrier, context)) = self.handoff_sent.take() {
                if removed.iter().any(|turn| turn.id == carrier) {
                    self.handoff_context = Some(context);
                } else {
                    self.handoff_sent = Some((carrier, context));
                }
            }
            if reached == turn_id {
                self.rewound_prompt = removed.first().map(|turn| turn.user_message.text.clone());
            }
            self.context_usage = None;
            self.plan.clear();
            self.usage_limit = None;
        }
        if reached.as_deref() != Some(turn_id) {
            let reason = error.unwrap_or_else(|| "the agent did not say why".to_owned());
            let what = match (&reached, files_restored) {
                (Some(_), _) => "Could only go back part of the way",
                (None, true) => "The files were restored, but the chat could not go back",
                (None, false) => "Could not go back to that message",
            };
            self.builder.add_notice(&format!("{what}: {reason}"), true, Some(now()));
        }
        self.changed();
        if std::mem::take(&mut self.sent_while_rewinding) {
            self.send_next_queued_prompt();
        }
    }

    // MARK: - Usage limits

    /// Whether the turn a usage limit ended goes on by itself once the limit has reset. Only
    /// with a known reset time.
    pub fn set_resume_at_reset(&mut self, resumes: bool) {
        if let Some(limit) = &mut self.usage_limit
            && limit.resets_at.is_some()
            && limit.resumes != resumes
        {
            limit.resumes = resumes;
            self.changed();
        }
    }

    /// Lets the turn a usage limit ended go on; queued messages follow it.
    pub fn resume_after_limit(&mut self) -> bool {
        if self.usage_limit.is_none()
            || self.phase != ChatPhase::Ready
            || self.interaction.is_some()
            || self.opening_in_flight.is_some()
            || self.rewinding
        {
            return false;
        }
        self.prompt(LIMIT_CONTINUATION);
        true
    }

    /// Goes on when the person asked for it and the limit has reset by `now`. The host calls
    /// this from time to time while [`usage_limit`](Self::usage_limit) says it resumes.
    pub fn resume_if_reset(&mut self, now: Date) -> bool {
        let due = self.usage_limit.as_ref().is_some_and(|limit| {
            limit.resumes && limit.resets_at.is_some_and(|resets_at| resets_at + LIMIT_RESET_MARGIN <= now)
        });
        if !due || !self.resume_after_limit() {
            return false;
        }
        self.resumed_by_itself = true;
        true
    }

    /// Stops the running turn. Queued prompts stay queued and go out after the next turn the
    /// person starts, not right after the stop.
    pub fn cancel(&mut self) {
        if self.phase != ChatPhase::Working || self.peer.is_none() {
            return;
        }
        let Some(session_id) = self.session_id.clone() else { return };
        self.fail_interaction();
        self.builder.mark_stop_requested(now());
        self.changed();
        if let Some((_, peer)) = self.peer.as_mut() {
            peer.notify("session/cancel", json!({"sessionId": session_id}));
        }
    }

    /// Asks the agent to summarize the conversation so far (its `/compact`).
    pub fn compact(&mut self) {
        if self.can_compact() {
            self.prompt("/compact");
        }
    }

    fn prompt(&mut self, text: &str) {
        if self.peer.is_none() {
            return;
        }
        let Some(session_id) = self.session_id.clone() else { return };
        let started = now();
        // A plan the agent finished belongs to the last turn; an unfinished one stays.
        if !self.plan.is_empty() && self.plan.iter().all(|e| e.status == PlanEntryStatus::Completed) {
            self.plan.clear();
        }
        self.builder.add_prompt(text, started);
        self.phase = ChatPhase::Working;
        self.usage_limit = None;
        self.limit_report = None;
        self.resumed_by_itself = false;
        self.turn_started_at = Some(started);
        self.report(AgentChatEvent::status(AgentStatus::Running));
        self.changed();
        let wire_text = if text != "/compact"
            && let Some(context) = self.handoff_context.take()
        {
            let wire_text = format!("{context}\n\n{text}");
            if let Some(turn) = self.builder.thread().turns.last() {
                self.handoff_sent = Some((turn.id.clone(), context));
            }
            wire_text
        } else {
            text.to_owned()
        };
        let params = json!({"sessionId": session_id, "prompt": [{"type": "text", "text": wire_text}]});
        self.send_request("session/prompt", params, Pending::Prompt);
    }

    fn finish_turn(&mut self, outcome: Result<Value, JsonRpcError>) {
        // An exit already ended the turn and said why.
        if outcome.as_ref().is_err_and(JsonRpcError::is_closed) {
            return;
        }
        self.fail_interaction();
        self.turn_started_at = None;
        self.phase = ChatPhase::Ready;
        // A stop holds the queue: sending it now would undo the stop.
        let mut sends_queue = true;
        let limit_report = self.limit_report.take();
        let resumed_by_itself = std::mem::take(&mut self.resumed_by_itself);
        match outcome {
            Ok(result) => {
                let stop_reason = result.get("stopReason").and_then(Value::as_str);
                self.builder.finish_turn(stop_reason, None, now());
                // The next queued message goes out at once: the agent keeps working, so the
                // turn's end is no news (`send_next_queued_prompt` reports it running).
                let continues = self.peer.is_some()
                    && self.queue.first().is_some_and(|m| self.editing_queued.as_ref() != Some(&m.id))
                    && self.interaction.is_none()
                    && self.opening_in_flight.is_none();
                if stop_reason == Some("cancelled") {
                    sends_queue = false;
                    self.report(AgentChatEvent::status(AgentStatus::Idle));
                } else if !continues {
                    let message = self.last_reply();
                    self.report(AgentChatEvent::Status {
                        status: AgentStatus::Waiting,
                        waiting_reason: Some(AgentWaitingReason::TurnEnded),
                        notify: true,
                        message,
                    });
                }
            }
            Err(error) => {
                self.builder.finish_turn(None, Some(&error.message), now());
                if let Some(resets_at) = limit_report {
                    // Every further message would be refused too: the queue waits.
                    sends_queue = false;
                    let resumes = resumed_by_itself && resets_at.is_some_and(|at| at > now());
                    self.usage_limit = Some(ChatUsageLimit { resets_at, resumes });
                }
                self.report(AgentChatEvent::Status {
                    status: AgentStatus::Error,
                    waiting_reason: None,
                    notify: true,
                    message: Some(error.message),
                });
            }
        }
        self.changed();
        if sends_queue {
            self.send_next_queued_prompt();
        }
    }

    fn send_next_queued_prompt(&mut self) {
        if self.phase != ChatPhase::Ready
            || self.interaction.is_some()
            || self.opening_in_flight.is_some()
            || self.rewinding
            || self.queue.is_empty()
        {
            return;
        }
        if self.editing_queued.as_ref() == Some(&self.queue[0].id) {
            self.queue_waits_for_edit = true;
            return;
        }
        let message = self.queue.remove(0);
        self.prompt(&message.text);
    }

    /// The last turn's answer, for the notification.
    fn last_reply(&self) -> Option<String> {
        self.builder.thread().turns.last()?.items.iter().rev().find_map(|item| match &item.kind {
            TurnItemKind::AssistantMessage { text, .. } => Some(text.chars().take(4_096).collect()),
            _ => None,
        })
    }

    fn local_id(&mut self, prefix: &str) -> String {
        let id = format!("{prefix}-{}", self.next_local_id);
        self.next_local_id += 1;
        id
    }

    fn send_request(&mut self, method: &str, params: Value, purpose: Pending) {
        let Some((peer_id, peer)) = self.peer.as_mut() else { return };
        let peer_id = *peer_id;
        match peer.request(method, params) {
            Ok(id) => {
                self.pending.insert((peer_id, id), purpose);
            }
            Err(error) => self.handle_response(purpose, Err(error)),
        }
    }

    // MARK: - Settings

    /// Changes one of the agent's session settings, such as the model, thinking level or mode.
    ///
    /// While the conversation is still opening (a start or restart; the old process may still
    /// be ending) the choice is kept and applied once it is open, before any prompt.
    pub fn set_config_option(&mut self, id: &str, value: &str) {
        if !self.is_running() {
            return;
        }
        let option = self.config_options.iter().find(|o| o.id == id);
        let is_current = option.is_some_and(|o| o.current_value == value);
        if option.is_some_and(|o| matches!(o.category.as_deref(), Some("model" | "thought_level"))) {
            self.expect_picked_options();
        }
        self.change_config_option(id, value);
        if is_current {
            // Nothing to ask the agent, but new chats start with this pick too.
            self.keep_options();
        }
    }

    /// The person picked a model or thinking level: reports both once the agent settled on them
    /// ([`AgentChatEvent::Picked`]).
    fn expect_picked_options(&mut self) {
        self.picked_options = Some(Vec::new());
    }

    /// The model the person picked for this conversation before its start: goes before the other
    /// opening options, since it decides which thinking levels there are.
    pub fn pick_opening_model(&mut self, id: &str, value: &str) {
        self.opening_options.retain(|(option, _)| option != id);
        self.opening_options.push_front((id.to_owned(), value.to_owned()));
        self.expect_picked_options();
        self.show_opening_options_in_seed();
    }

    fn change_config_option(&mut self, id: &str, value: &str) {
        if self.phase == ChatPhase::Starting || self.peer.is_none() {
            self.opening_options.retain(|(option, _)| option != id);
            self.opening_options.push_back((id.to_owned(), value.to_owned()));
            // The chip shows the choice until the opened conversation reports its settings.
            if let Some(option) = self.config_options.iter_mut().find(|o| o.id == id) {
                option.current_value = value.to_owned();
            }
            self.changed();
            return;
        }
        let Some(session_id) = self.session_id.clone() else { return };
        let Some(option) = self.config_options.iter().find(|o| o.id == id) else { return };
        if option.current_value == value {
            return;
        }
        let params = json!({"sessionId": session_id, "configId": id, "value": value});
        self.send_request("session/set_config_option", params, Pending::SetConfig { id: id.to_owned() });
    }

    /// Settings a new conversation starts with (a thread whose model and thinking level were
    /// chosen before its first message), as (option id, value). They are applied in order once
    /// the conversation is open, each after the agent answered the one before (a model
    /// changes which thinking levels there are), and prompts wait until the last is through.
    /// A value the agent does not offer is skipped.
    pub fn set_opening_options(&mut self, options: Vec<(String, String)>) {
        self.opening_options = options.into();
        self.show_opening_options_in_seed();
        if self.phase == ChatPhase::Ready && self.opening_in_flight.is_none() {
            self.apply_opening_options();
        }
    }

    /// Whether opening options still wait to be applied or answered.
    pub fn has_opening_options(&self) -> bool {
        self.opening_in_flight.is_some() || !self.opening_options.is_empty()
    }

    /// Sends the next opening option that changes something; once none is left, the queue
    /// goes out.
    fn apply_opening_options(&mut self) {
        while let Some((id, value)) = self.opening_options.pop_front() {
            let changes = self.config_options.iter().any(|option| {
                option.id == id
                    && option.current_value != value
                    && option.values.iter().any(|offered| offered.value == value)
            });
            if changes && self.peer.is_some() {
                self.opening_in_flight = Some((id.clone(), value.clone()));
                self.change_config_option(&id, &value);
                // Keep the user's pre-selected choice visible while SetConfig is in flight.
                if let Some(option) = self.config_options.iter_mut().find(|o| o.id == id) {
                    option.current_value = value;
                }
                return;
            }
        }
        self.keep_options();
        self.send_next_queued_prompt();
    }

    /// The model and thinking level the conversation was on when it was last open, as an
    /// earlier session reported them ([`AgentChatEvent::Settings`]). Set before `start`.
    pub fn set_kept_options(&mut self, options: Vec<(String, String)>) {
        self.kept_options = options;
    }

    /// Puts the kept settings before the waiting ones, model first (it changes which thinking
    /// levels there are). A choice made since wins over the kept value.
    fn requeue_kept_options(&mut self) {
        let mut waiting = std::mem::take(&mut self.opening_options);
        for (id, kept) in &self.kept_options {
            let chosen = waiting.iter().position(|(option, _)| option == id);
            let value = chosen.and_then(|index| waiting.remove(index)).map_or(kept.clone(), |(_, v)| v);
            self.opening_options.push_back((id.clone(), value));
        }
        self.opening_options.append(&mut waiting);
        self.show_opening_options_in_seed();
    }

    /// Remembers and reports the model, thinking level and permissions once the agent's own report of them
    /// is settled: not while options still wait, when it still shows its defaults.
    fn keep_options(&mut self) {
        if !matches!(self.phase, ChatPhase::Ready | ChatPhase::Working)
            || self.config_options_seeded
            || self.has_opening_options()
        {
            return;
        }
        let current = |categories: &[&str]| -> Vec<(String, String)> {
            categories
                .iter()
                .filter_map(|category| {
                    self.config_options.iter().find(|o| o.category.as_deref() == Some(*category))
                })
                .map(|option| (option.id.clone(), option.current_value.clone()))
                .collect()
        };
        let kept = current(&["model", "thought_level", "mode"]);
        let picked = current(&["model", "thought_level"]);
        if !kept.is_empty() && kept != self.kept_options {
            self.kept_options = kept.clone();
            self.report(AgentChatEvent::Settings(kept));
        }
        if !picked.is_empty() && self.picked_options.as_ref().is_some_and(|last| *last != picked) {
            self.picked_options = Some(picked.clone());
            self.report(AgentChatEvent::Picked(picked));
        }
    }

    /// The agent is gone, or about to be replaced, before it answered an opening option: its
    /// answer will never come, so the option goes back to the front for the conversation the
    /// next start opens, and prompts no longer wait for it.
    fn retire_opening_option(&mut self) {
        if let Some(option) = self.opening_in_flight.take() {
            self.opening_options.push_front(option);
        }
    }

    /// What the agent offers a new conversation (its models, thinking levels and modes), read
    /// from a throwaway one: starts the agent, applies `opening` (a model changes which
    /// thinking levels there are), reads the settings and ends the agent. Blocks up to
    /// `timeout`; empty when no conversation opened in time. For a session never started.
    pub fn probe_config_options(
        mut self,
        opening: Vec<(String, String)>,
        timeout: Duration,
    ) -> Vec<AgentChatConfigOption> {
        self.set_opening_options(opening);
        self.start(None);
        let deadline = Instant::now() + timeout;
        let options = loop {
            self.process_events();
            match self.phase {
                ChatPhase::Ready if !self.has_opening_options() => break self.config_options.clone(),
                ChatPhase::Stopped(_) => break Vec::new(),
                _ => {}
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break Vec::new();
            }
            self.wait_and_process_events(left.min(Duration::from_millis(100)));
        };
        self.shutdown();
        // Wait for the throwaway agent process to exit before the caller removes its temporary
        // working directory so child helpers don't run inside a deleted directory.
        let stop_deadline = Instant::now() + Duration::from_secs(4);
        while !self.retiring.is_empty() {
            let left = stop_deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            self.wait_and_process_events(left.min(Duration::from_millis(50)));
        }
        options
    }

    // MARK: - Interactions

    /// Answers a permission request with one of its options.
    pub fn choose_permission_option(&mut self, option_id: &str) {
        let Some(ChatInteraction::Permission(permission)) = &self.interaction else { return };
        let Some(option) = permission.options.iter().find(|o| o.id == option_id) else { return };
        let decision = ApprovalDecision::of_option_kind(&option.kind);
        if let Some(id) = self.interaction_item_id.clone() {
            self.builder.resolve_approval(&id, decision, now());
        }
        self.resolve_interaction(Ok(json!({"outcome": {"outcome": "selected", "optionId": option_id}})));
    }

    /// Answers a question form: per field key, the chosen labels or the typed answer under its
    /// `other_key`.
    pub fn answer_question(&mut self, content: Map<String, Value>) {
        let Some(ChatInteraction::Question(question)) = &self.interaction else { return };
        let answers = question.answers(&content);
        if let Some(id) = self.interaction_item_id.clone() {
            self.builder.resolve_user_input(&id, Some(answers), now());
        }
        self.resolve_interaction(Ok(json!({"action": "accept", "content": Value::Object(content)})));
    }

    pub fn decline_question(&mut self) {
        if !matches!(self.interaction, Some(ChatInteraction::Question(_))) {
            return;
        }
        if let Some(id) = self.interaction_item_id.clone() {
            self.builder.resolve_user_input(&id, None, now());
        }
        self.resolve_interaction(Ok(json!({"action": "decline"})));
    }

    fn resolve_interaction(&mut self, result: Result<Value, JsonRpcError>) {
        let reply = self.interaction_reply.take();
        self.interaction = None;
        self.interaction_item_id = None;
        if let Some((peer_id, id)) = reply {
            self.reply_to(peer_id, id, result);
        }
        self.show_next_interaction();
    }

    /// The next request waiting for an answer; with none, the turn runs on.
    fn show_next_interaction(&mut self) {
        if let Some(next) = self.queued_interactions.pop_front() {
            self.show_interaction(next);
            return;
        }
        if self.phase == ChatPhase::Working {
            self.report(AgentChatEvent::status(AgentStatus::Running));
        }
        self.changed();
    }

    /// Withdraws the pending requests when their turn ends or the person stops it.
    fn fail_interaction(&mut self) {
        // The waiting ones first, so withdrawing the one on screen shows none of them.
        for request in std::mem::take(&mut self.queued_interactions) {
            let reply = request.interaction.cancelled_reply();
            self.reply_to(request.peer_id, request.id, Ok(reply));
        }
        let Some(interaction) = &self.interaction else { return };
        let reply = interaction.cancelled_reply();
        self.withdraw_interaction_item();
        self.resolve_interaction(Ok(reply));
    }

    /// The agent gave up on a request it made (`$/cancel_request`, e.g. after steering). `id`
    /// names it; without one, the request on screen.
    fn withdraw_request(&mut self, id: Option<&Value>) {
        let on_screen =
            self.interaction_reply.as_ref().is_some_and(|(_, reply_id)| id.is_none_or(|id| id == reply_id));
        let request = if on_screen {
            self.withdraw_interaction_item();
            self.interaction = None;
            self.interaction_item_id = None;
            self.interaction_reply.take()
        } else {
            let Some(id) = id else { return };
            let Some(index) = self.queued_interactions.iter().position(|r| r.id == *id) else { return };
            self.queued_interactions.remove(index).map(|r| (r.peer_id, r.id))
        };
        // JSON-RPC answers a cancelled request all the same.
        if let Some((peer_id, id)) = request {
            let cancelled = JsonRpcError::new(JsonRpcError::REQUEST_CANCELLED, "Request cancelled");
            self.reply_to(peer_id, id, Err(cancelled));
        }
        if on_screen {
            self.show_next_interaction();
        }
    }

    /// The request on screen went unanswered: its turn item says so.
    fn withdraw_interaction_item(&mut self) {
        let (Some(id), Some(interaction)) = (self.interaction_item_id.clone(), &self.interaction) else {
            return;
        };
        match interaction {
            ChatInteraction::Permission(_) => {
                self.builder.resolve_approval(&id, ApprovalDecision::Cancel, now())
            }
            ChatInteraction::Question(_) => self.builder.resolve_user_input(&id, None, now()),
        }
    }

    fn reply_to(&mut self, peer_id: u64, id: Value, result: Result<Value, JsonRpcError>) {
        match self.peer.as_mut() {
            Some((current, peer)) if *current == peer_id => peer.reply(id, result),
            _ => {
                if let Some(peer) = self.retiring.get_mut(&peer_id) {
                    peer.reply(id, result);
                }
            }
        }
    }

    // MARK: - Messages from the agent

    fn handle_notification(&mut self, method: &str, params: &Value) {
        match method {
            "session/update" => {
                let matches_session = self.session_id.is_none()
                    || params.get("sessionId").and_then(Value::as_str) == self.session_id.as_deref();
                if let Some(update) = params.get("update").filter(|_| matches_session) {
                    self.apply(update);
                }
            }
            "_session/prompt_id" => {
                if let Some(prompt_id) = params.get("promptId").and_then(Value::as_str) {
                    self.builder.set_prompt_id(prompt_id);
                    self.changed();
                }
            }
            "_session/usage_limit" => {
                let resets_at = params
                    .get("resetsAt")
                    .and_then(JsonValueExt::int)
                    .and_then(|seconds| Date::from_timestamp(seconds, 0));
                self.limit_report = Some(resets_at);
            }
            "_omp/compaction/start" => {
                let notice = self.builder.add_notice("Compacting context…", false, Some(now()));
                self.compaction_notice = Some(notice);
                self.changed();
            }
            "_omp/compaction/end" => {
                // One row per compaction: its progress notice says how it ended, or goes when
                // nothing was compacted. Agents that only report the end get a new row.
                let outcome =
                    if let Some(message) = params.get("errorMessage").and_then(Value::non_empty_string) {
                        Some((format!("Context compaction failed: {message}"), true))
                    } else if params.get("aborted").and_then(Value::as_bool) != Some(true)
                        && params.get("skipped").and_then(Value::as_bool) != Some(true)
                    {
                        Some(("Context compacted".to_owned(), false))
                    } else {
                        None
                    };
                match (self.compaction_notice.take(), outcome) {
                    (Some(notice), Some((text, is_error))) => {
                        self.builder.replace_notice(&notice, &text, is_error, Some(now()));
                    }
                    (Some(notice), None) => self.builder.remove_item(&notice),
                    (None, Some((text, is_error))) => {
                        self.builder.add_notice(&text, is_error, Some(now()));
                    }
                    (None, None) => {}
                }
                self.changed();
            }
            "$/cancel_request" => {
                // omp names the request `requestId` (ACP); JSON-RPC's usual key is `id`.
                let id = params.get("requestId").or_else(|| params.get("id"));
                self.withdraw_request(id);
            }
            _ => {}
        }
    }

    fn apply(&mut self, update: &Value) {
        match update.get("sessionUpdate").and_then(Value::as_str) {
            Some("plan") => {
                self.plan = update
                    .get("entries")
                    .and_then(Value::as_array)
                    .map(|entries| {
                        entries
                            .iter()
                            .filter_map(|entry| {
                                let content = entry.get("content").and_then(Value::non_empty_string)?;
                                let status = match entry.get("status").and_then(Value::as_str) {
                                    Some("completed") => PlanEntryStatus::Completed,
                                    Some("in_progress") => PlanEntryStatus::InProgress,
                                    _ => PlanEntryStatus::Pending,
                                };
                                Some(AgentChatPlanEntry { content: content.to_owned(), status })
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                self.changed();
            }
            Some("config_option_update") => {
                let options = AgentChatConfigOption::parse(update.get("configOptions"));
                if !options.is_empty() {
                    self.config_options = options;
                    self.config_options_seeded = false;
                    self.keep_options();
                    self.changed();
                }
            }
            Some("current_mode_update") => {
                if let Some(mode) = update.get("currentModeId").and_then(Value::as_str)
                    && let Some(option) =
                        self.config_options.iter_mut().find(|o| o.category.as_deref() == Some("mode"))
                {
                    option.current_value = mode.to_owned();
                    self.changed();
                }
            }
            Some("session_info_update") => {
                if let Some(title) = update.get("title").and_then(Value::non_empty_string) {
                    self.report(AgentChatEvent::Title(title.to_owned()));
                }
            }
            Some("usage_update") => {
                if let (Some(used), Some(size)) = (
                    update.get("used").and_then(JsonValueExt::int),
                    update.get("size").and_then(JsonValueExt::int),
                ) && size > 0
                {
                    self.context_usage = Some((used, size));
                    self.changed();
                }
            }
            Some("available_commands_update") => {
                self.commands = AgentChatCommand::parse(update.get("availableCommands"));
                self.commands_version = self.commands_version.wrapping_add(1);
                self.changed();
            }
            _ => {
                if self.builder.apply(update, now()) {
                    self.changed();
                }
            }
        }
    }

    fn handle_request(&mut self, peer_id: u64, id: Value, method: &str, params: &Value) {
        match method {
            "session/request_permission" => {
                let tool_call = params.get("toolCall").cloned().unwrap_or(Value::Null);
                let options: Vec<ApprovalOption> = params
                    .get("options")
                    .and_then(Value::as_array)
                    .map(|options| {
                        options
                            .iter()
                            .filter_map(|option| {
                                let option_id = option.get("optionId").and_then(Value::as_str)?;
                                Some(ApprovalOption::new(
                                    option_id,
                                    option.get("name").and_then(Value::as_str).unwrap_or(option_id),
                                    option.get("kind").and_then(Value::as_str).unwrap_or(""),
                                ))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                if options.is_empty() {
                    self.reply_to(peer_id, id, Ok(json!({"outcome": {"outcome": "cancelled"}})));
                    return;
                }
                let title = tool_call
                    .get("title")
                    .and_then(Value::non_empty_string)
                    .unwrap_or("Run a tool")
                    .to_owned();
                let command = tool_call
                    .get("rawInput")
                    .and_then(|i| i.get("command"))
                    .and_then(Value::non_empty_string);
                let permission = AgentChatPermission {
                    detail: command.filter(|c| *c != title && format!("$ {c}") != title).map(str::to_owned),
                    kind: ApprovalKind::of_acp_kind(tool_call.get("kind").and_then(Value::as_str)),
                    options,
                    title: title.clone(),
                };
                let request = ApprovalRequest {
                    id: self.local_id("approval"),
                    kind: permission.kind,
                    detail: permission.subject(),
                    reason: permission.reason(),
                    options: permission.options.clone(),
                    decision: None,
                };
                self.present(InteractionRequest {
                    interaction: ChatInteraction::Permission(permission),
                    peer_id,
                    id,
                    reason: AgentWaitingReason::Approval,
                    message: Some(title),
                    item: InteractionItem::Approval(request),
                });
            }
            "elicitation/create" => {
                let question = (params.get("mode").and_then(Value::as_str).unwrap_or("form") == "form")
                    .then(|| {
                        AgentChatQuestion::new(
                            params.get("message").and_then(Value::as_str).unwrap_or(""),
                            params.get("requestedSchema").unwrap_or(&Value::Null),
                        )
                    })
                    .flatten();
                let Some(question) = question else {
                    self.reply_to(peer_id, id, Ok(json!({"action": "decline"})));
                    return;
                };
                let message = question.fields.first().map(|f| f.title.clone());
                let item_id = self.local_id("question");
                let request = question.user_input_request(&item_id);
                self.present(InteractionRequest {
                    interaction: ChatInteraction::Question(question),
                    peer_id,
                    id,
                    reason: AgentWaitingReason::Question,
                    message,
                    item: InteractionItem::UserInput(request),
                });
            }
            _ => self.reply_to(
                peer_id,
                id,
                Err(JsonRpcError::new(JsonRpcError::METHOD_NOT_FOUND, format!("Method not found: {method}"))),
            ),
        }
    }

    /// Shows the agent's request, or queues it behind the one on screen: a request is never
    /// answered on the person's behalf because another came in.
    fn present(&mut self, request: InteractionRequest) {
        if self.interaction.is_some() {
            self.queued_interactions.push_back(request);
            return;
        }
        self.show_interaction(request);
    }

    fn show_interaction(&mut self, request: InteractionRequest) {
        let InteractionRequest { interaction, peer_id, id, reason, message, item } = request;
        self.interaction = Some(interaction);
        self.interaction_reply = Some((peer_id, id));
        match item {
            InteractionItem::Approval(request) => {
                self.interaction_item_id = Some(request.id.clone());
                self.builder.add_approval(request, now());
            }
            InteractionItem::UserInput(request) => {
                self.interaction_item_id = Some(request.id.clone());
                self.builder.add_user_input(request, now());
            }
        }
        self.report(AgentChatEvent::Status {
            status: AgentStatus::Waiting,
            waiting_reason: Some(reason),
            notify: true,
            message,
        });
        self.changed();
    }

    // MARK: - Output

    fn report(&mut self, event: AgentChatEvent) {
        if let Some(callback) = self.on_event.as_mut() {
            callback(&event);
        }
    }

    fn changed(&mut self) {
        if let Some(callback) = self.on_change.as_mut() {
            callback();
        }
    }
}

fn now() -> Date {
    Utc::now()
}

const HANDOFF_MAX_CHARS: usize = 6_000;
const HANDOFF_USER_MAX_CHARS: usize = 600;
const HANDOFF_ASSISTANT_MAX_CHARS: usize = 1_000;

/// Builds a compact handoff summary from prior agent conversation segments (`(agent_name, turns)`)
/// to prepend to the next agent's first prompt. Returns `None` when there are no prior turns.
pub fn build_handoff_context(segments: &[(&str, &[soprano_agents::Turn])]) -> Option<String> {
    let mut blocks: Vec<String> = Vec::new();
    for (agent_name, turns) in segments {
        for turn in *turns {
            let mut block = String::new();
            let user = truncate_chars(turn.user_message.text.trim(), HANDOFF_USER_MAX_CHARS);
            if !user.is_empty() {
                block.push_str("User: ");
                block.push_str(&user);
            }
            for steer in &turn.steers {
                let s = truncate_chars(steer.text.trim(), HANDOFF_USER_MAX_CHARS);
                if !s.is_empty() {
                    if !block.is_empty() {
                        block.push('\n');
                    }
                    block.push_str("User (follow-up): ");
                    block.push_str(&s);
                }
            }
            let answer = last_assistant_text(turn);
            if let Some(answer) = answer {
                let compact = truncate_chars(answer.trim(), HANDOFF_ASSISTANT_MAX_CHARS);
                if !compact.is_empty() {
                    if !block.is_empty() {
                        block.push('\n');
                    }
                    block.push_str(agent_name);
                    block.push_str(": ");
                    block.push_str(&compact);
                }
            }
            let mut touched: Vec<&str> = Vec::new();
            for item in &turn.items {
                if let TurnItemKind::FileChange(changes) = &item.kind {
                    for change in changes {
                        let path = change.move_path.as_deref().unwrap_or(&change.path);
                        if !touched.contains(&path) {
                            touched.push(path);
                        }
                    }
                }
            }
            if !touched.is_empty() {
                if !block.is_empty() {
                    block.push('\n');
                }
                block.push_str("Changed files: ");
                block.push_str(&touched.join(", "));
            }
            if !block.is_empty() {
                blocks.push(block);
            }
        }
    }
    if blocks.is_empty() {
        return None;
    }
    // Keep the most recent turns within the character budget.
    let mut kept: Vec<String> = Vec::new();
    let mut total = 0usize;
    for block in blocks.into_iter().rev() {
        let len = block.chars().count();
        if !kept.is_empty() && total + len + 2 > HANDOFF_MAX_CHARS {
            break;
        }
        total += len + 2;
        kept.push(block);
    }
    kept.reverse();
    Some(format!(
        "<conversation_handoff>\nEarlier turns in this chat tab handled by another agent (continue from here without repeating finished work):\n\n{}\n</conversation_handoff>",
        kept.join("\n\n")
    ))
}

fn last_assistant_text(turn: &soprano_agents::Turn) -> Option<&str> {
    turn.items
        .iter()
        .rev()
        .find_map(|item| match &item.kind {
            TurnItemKind::AssistantMessage { text, is_final: true } if !text.trim().is_empty() => {
                Some(text.as_str())
            }
            _ => None,
        })
        .or_else(|| {
            turn.items.iter().rev().find_map(|item| match &item.kind {
                TurnItemKind::AssistantMessage { text, .. } if !text.trim().is_empty() => Some(text.as_str()),
                _ => None,
            })
        })
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let kept: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() { format!("{kept}…") } else { kept }
}

#[cfg(test)]
mod handoff_tests {
    use super::*;
    use soprano_agents::{FileChange, FileChangeKind, Turn, TurnItem, TurnItemStatus};

    #[test]
    fn handoff_context_is_none_for_empty_segments_and_includes_prompts_answers_and_files() {
        assert_eq!(build_handoff_context(&[]), None);
        assert_eq!(build_handoff_context(&[("Claude Code", &[])]), None);

        let mut turn = Turn::new("t1", UserMessage::new("u1", "Fix the header layout", None));
        turn.items.push(TurnItem::with_status(
            "fc1",
            TurnItemKind::FileChange(vec![FileChange::new("src/header.rs", FileChangeKind::Update)]),
            TurnItemStatus::Completed,
        ));
        turn.items.push(TurnItem::with_status(
            "a1",
            TurnItemKind::AssistantMessage { text: "Updated padding in header.rs.".into(), is_final: true },
            TurnItemStatus::Completed,
        ));

        let summary = build_handoff_context(&[("Claude Code", &[turn])]).expect("summary");
        assert!(summary.contains("<conversation_handoff>"));
        assert!(summary.contains("User: Fix the header layout"));
        assert!(summary.contains("Claude Code: Updated padding in header.rs."));
        assert!(summary.contains("Changed files: src/header.rs"));
    }
}
