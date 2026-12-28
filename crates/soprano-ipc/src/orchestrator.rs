//! Built-in stdio MCP server (`soprano orchestrator-mcp`) and CLI helper (`soprano orchestrate`)
//! for cross-provider agent orchestration inside Soprano.
//!
//! Speaks standard MCP JSON-RPC 2.0 over newline-delimited stdio and forwards tool calls over
//! Soprano's local IPC socket to the running app's [`Orchestrator`].

use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Write};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::cli::{CliHost, endpoint_from_environment};
use crate::protocol::{Request, Response};
use crate::transport::{Endpoint, endpoint_for_pid, send};

/// Default wait timeout for `mode: "wait"` (matches T3's 45s default).
const DEFAULT_WAIT_MS: u64 = 45_000;
/// Maximum wait timeout for `mode: "wait"`.
const MAX_WAIT_MS: u64 = 300_000;
/// Poll interval while waiting for a delegated task to finish.
const WAIT_POLL_INTERVAL: Duration = Duration::from_millis(500);

/// Parent context carried by an `orchestrator-mcp` invocation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OrchestratorContext {
    pub endpoint: Option<Endpoint>,
    pub parent_pane_id: Option<String>,
    pub parent_tab_id: Option<String>,
    pub parent_cwd: Option<String>,
    pub parent_profile_id: Option<String>,
}

impl OrchestratorContext {
    /// Parses flags from `args` (`--socket`, `--app-pid`, `--parent-pane`, `--parent-tab`,
    /// `--parent-cwd`, `--parent-profile`) with environment fallbacks.
    pub fn from_args_and_env(args: &[String], env: &HashMap<String, String>) -> Self {
        let mut socket: Option<String> = None;
        let mut app_pid: Option<String> = None;
        let mut parent_pane_id: Option<String> = None;
        let mut parent_tab_id: Option<String> = None;
        let mut parent_cwd: Option<String> = None;
        let mut parent_profile_id: Option<String> = None;

        let mut i = 0;
        while i < args.len() {
            let next = args.get(i + 1).cloned();
            match args[i].as_str() {
                "--socket" => {
                    socket = next;
                    i += 2;
                }
                "--app-pid" => {
                    app_pid = next;
                    i += 2;
                }
                "--parent-pane" => {
                    parent_pane_id = next;
                    i += 2;
                }
                "--parent-tab" => {
                    parent_tab_id = next;
                    i += 2;
                }
                "--parent-cwd" => {
                    parent_cwd = next;
                    i += 2;
                }
                "--parent-profile" => {
                    parent_profile_id = next;
                    i += 2;
                }
                _ => {
                    i += 1;
                }
            }
        }

        let endpoint = socket
            .filter(|s| !s.is_empty())
            .map(Endpoint::new)
            .or_else(|| app_pid.filter(|p| !p.is_empty()).map(endpoint_for_pid))
            .or_else(|| endpoint_from_environment(env));

        let env_non_empty = |key: &str| env.get(key).filter(|v| !v.is_empty()).cloned();

        Self {
            endpoint,
            parent_pane_id: parent_pane_id
                .or_else(|| env_non_empty("SOPRANO_ORCH_PANE_ID"))
                .or_else(|| env_non_empty("SOPRANO_PANE_ID")),
            parent_tab_id: parent_tab_id
                .or_else(|| env_non_empty("SOPRANO_ORCH_TAB_ID"))
                .or_else(|| env_non_empty("SOPRANO_TAB_ID")),
            parent_cwd: parent_cwd.or_else(|| env_non_empty("SOPRANO_ORCH_CWD")),
            parent_profile_id: parent_profile_id
                .or_else(|| env_non_empty("SOPRANO_ORCH_PROFILE"))
                .or_else(|| env_non_empty("SOPRANO_AGENT_PROFILE")),
        }
    }

    pub fn request(&self, action: &str, arguments: &Value) -> Request {
        Request::Orchestrator {
            action: action.to_owned(),
            arguments_json: arguments.to_string(),
            parent_pane_id: self.parent_pane_id.clone(),
            parent_tab_id: self.parent_tab_id.clone(),
            parent_cwd: self.parent_cwd.clone(),
            parent_profile_id: self.parent_profile_id.clone(),
        }
    }
}

/// The MCP tool catalog exposed by `soprano-orchestrator`.
pub fn tool_definitions() -> Value {
    json!([
        {
            "name": "orchestrator_capabilities",
            "description": "List available AI providers (claude-code, codex, agy, omp, opencode, hermes), their discovered models and thinking options, and git worktree isolation support for delegate_task. Call once before delegating to another provider or model.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "search": {
                        "type": "string",
                        "description": "Optional substring filter over provider ids, names, or models."
                    }
                }
            }
        },
        {
            "name": "delegate_task",
            "description": "Start a child subagent on any installed provider and model with a self-contained task (no parent history). Use isolation:'worktree' for an isolated git worktree checkout on its own branch, or 'shared' (default) to work in the parent checkout. In mode:'async' (default), returns taskId immediately and Soprano notifies you when the child finishes; in mode:'wait', waits up to timeoutMs and returns the result.",
            "inputSchema": {
                "type": "object",
                "required": ["task"],
                "properties": {
                    "task": {
                        "type": "string",
                        "description": "Clear, self-contained task description for the child subagent."
                    },
                    "title": {
                        "type": "string",
                        "description": "Short human-readable title shown in Soprano's Subagents panel (e.g. 'Review PR #4 with Codex')."
                    },
                    "role": {
                        "type": "string",
                        "enum": ["implementation", "research", "review", "design", "test", "general"],
                        "description": "Role of this delegated subagent."
                    },
                    "provider": {
                        "type": "string",
                        "description": "Provider profile id (claude-code, codex, agy, omp, opencode, hermes). Defaults to the parent's provider."
                    },
                    "model": {
                        "type": "string",
                        "description": "Model id or display name from orchestrator_capabilities for the chosen provider."
                    },
                    "thinking": {
                        "type": "string",
                        "description": "Optional thinking or reasoning effort level (e.g. low, medium, high, xhigh, max)."
                    },
                    "isolation": {
                        "type": "string",
                        "enum": ["shared", "worktree"],
                        "description": "'shared' (default): parent working directory. 'worktree': isolated git worktree on a new branch from HEAD."
                    },
                    "mode": {
                        "type": "string",
                        "enum": ["async", "wait"],
                        "description": "'async' (default) returns taskId immediately; 'wait' waits up to timeoutMs for completion."
                    },
                    "timeoutMs": {
                        "type": "number",
                        "description": "Maximum wait duration in milliseconds when mode is 'wait' (default 45000, max 300000)."
                    }
                }
            }
        },
        {
            "name": "task_status",
            "description": "Read the current status, duration, provider, model, branch, live activity, recent steps, and final result (summary) or error of one delegated subagent task.",
            "inputSchema": {
                "type": "object",
                "required": ["taskId"],
                "properties": {
                    "taskId": {
                        "type": "string",
                        "description": "The taskId returned by delegate_task."
                    }
                }
            }
        },
        {
            "name": "task_list",
            "description": "List all delegated subagents spawned by this parent thread with their statuses, providers, models, branches, durations, and summary previews.",
            "inputSchema": {
                "type": "object",
                "properties": {}
            }
        },
        {
            "name": "task_send",
            "description": "Send a follow-up message to an existing delegated subagent thread, even after its previous turn finished, continuing its conversation.",
            "inputSchema": {
                "type": "object",
                "required": ["taskId", "message"],
                "properties": {
                    "taskId": {
                        "type": "string",
                        "description": "The taskId returned by delegate_task."
                    },
                    "message": {
                        "type": "string",
                        "description": "Follow-up prompt or question to send to the subagent."
                    },
                    "mode": {
                        "type": "string",
                        "enum": ["async", "wait"],
                        "description": "'async' (default) returns immediately; 'wait' waits for the follow-up turn to finish."
                    },
                    "timeoutMs": {
                        "type": "number",
                        "description": "Maximum wait duration in milliseconds when mode is 'wait' (default 45000)."
                    }
                }
            }
        },
        {
            "name": "task_cancel",
            "description": "Stop or interrupt a running delegated subagent.",
            "inputSchema": {
                "type": "object",
                "required": ["taskId"],
                "properties": {
                    "taskId": {
                        "type": "string",
                        "description": "The taskId to stop."
                    }
                }
            }
        }
    ])
}

/// Runs `soprano orchestrator-mcp …` on stdin/stdout until EOF.
pub fn run_mcp_subcommand(args: &[String], env: &HashMap<String, String>) -> Option<i32> {
    if args.get(1).map(String::as_str) != Some("orchestrator-mcp") {
        return None;
    }
    let context = OrchestratorContext::from_args_and_env(&args[2..], env);
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = BufReader::new(stdin.lock());
    let mut writer = stdout.lock();
    let code =
        serve_mcp(&mut reader, &mut writer, &context, &mut |endpoint, request| send(endpoint, request));
    Some(code)
}

/// Runs `soprano orchestrate <action> [json]` as a one-shot CLI fallback.
pub fn run_cli_subcommand(
    args: &[String],
    env: &HashMap<String, String>,
    host: &mut dyn CliHost,
) -> Option<i32> {
    if args.get(1).map(String::as_str) != Some("orchestrate") {
        return None;
    }
    let action = match args.get(2).map(String::as_str) {
        Some("help" | "--help" | "-h") | None => {
            host.write_stdout(
                "Usage: soprano orchestrate <orchestrator_capabilities|delegate_task|task_status|task_list|task_send|task_cancel> [json]\n",
            );
            return Some(if args.get(2).is_some() { 0 } else { 2 });
        }
        Some(action) => action,
    };
    let raw_json = args.get(3).map(String::as_str).unwrap_or("{}");
    let arguments: Value = match serde_json::from_str(raw_json) {
        Ok(value) => value,
        Err(error) => {
            host.write_stderr(&format!("Invalid JSON arguments: {error}\n"));
            return Some(2);
        }
    };
    let mut context = OrchestratorContext::from_args_and_env(&args[4..], env);
    if context.parent_cwd.is_none() {
        let cwd = host.current_directory();
        if !cwd.as_os_str().is_empty() {
            context.parent_cwd = Some(cwd.to_string_lossy().into_owned());
        }
    }
    let Some(endpoint) = context.endpoint.clone() else {
        host.write_stderr("Soprano orchestrator requires SOPRANO_SOCKET or SOPRANO_APP_PID.\n");
        return Some(1);
    };
    let request = context.request(action, &arguments);
    match host.send(&endpoint, &request) {
        Ok(Some(Response::Ok { output })) => {
            let line = if output.ends_with('\n') { output } else { format!("{output}\n") };
            host.write_stdout(&line);
            Some(0)
        }
        Ok(Some(Response::Error { error })) => {
            let line = if error.ends_with('\n') { error } else { format!("{error}\n") };
            host.write_stderr(&line);
            Some(1)
        }
        Ok(None) | Err(_) => {
            host.write_stderr("Could not reach the running Soprano app.\n");
            Some(1)
        }
    }
}

/// Processes MCP JSON-RPC 2.0 lines from `reader` and writes responses to `writer`.
pub fn serve_mcp<R, W, F>(
    reader: &mut R,
    writer: &mut W,
    context: &OrchestratorContext,
    transport: &mut F,
) -> i32
where
    R: BufRead,
    W: Write,
    F: FnMut(&Endpoint, &Request) -> io::Result<Option<Response>>,
{
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => return 0,
            Ok(_) => {}
            Err(_) => return 1,
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(message) = serde_json::from_str::<Value>(trimmed) else {
            let response = json!({
                "jsonrpc": "2.0",
                "id": Value::Null,
                "error": { "code": -32700, "message": "Parse error" }
            });
            if write_json_line(writer, &response).is_err() {
                return 1;
            }
            continue;
        };
        if let Some(response) = handle_mcp_message(&message, context, transport)
            && write_json_line(writer, &response).is_err()
        {
            return 1;
        }
    }
}

fn write_json_line<W: Write>(writer: &mut W, value: &Value) -> io::Result<()> {
    serde_json::to_writer(&mut *writer, value)?;
    writer.write_all(b"\n")?;
    writer.flush()
}

fn handle_mcp_message<F>(message: &Value, context: &OrchestratorContext, transport: &mut F) -> Option<Value>
where
    F: FnMut(&Endpoint, &Request) -> io::Result<Option<Response>>,
{
    let method = message.get("method").and_then(Value::as_str).unwrap_or("");
    let id = message.get("id").cloned();

    // JSON-RPC notifications (no `id`) receive no reply.
    if id.is_none() || method.starts_with("notifications/") {
        return None;
    }
    let id = id.unwrap_or(Value::Null);

    match method {
        "initialize" => {
            let protocol_version = message
                .get("params")
                .and_then(|p| p.get("protocolVersion"))
                .and_then(Value::as_str)
                .unwrap_or("2024-11-05");
            Some(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": protocol_version,
                    "capabilities": {
                        "tools": {}
                    },
                    "serverInfo": {
                        "name": "soprano-orchestrator",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                }
            }))
        }
        "ping" => Some(json!({ "jsonrpc": "2.0", "id": id, "result": {} })),
        "tools/list" => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "tools": tool_definitions()
            }
        })),
        "tools/call" => {
            let params = message.get("params").cloned().unwrap_or_else(|| json!({}));
            let tool_name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let arguments = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
            let (text, is_error) = call_tool(tool_name, &arguments, context, transport);
            Some(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "content": [{ "type": "text", "text": text }],
                    "isError": is_error
                }
            }))
        }
        _ => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {
                "code": -32601,
                "message": format!("Method not found: {method}")
            }
        })),
    }
}

fn call_tool<F>(
    tool_name: &str,
    arguments: &Value,
    context: &OrchestratorContext,
    transport: &mut F,
) -> (String, bool)
where
    F: FnMut(&Endpoint, &Request) -> io::Result<Option<Response>>,
{
    let Some(endpoint) = context.endpoint.as_ref() else {
        return (
            json!({"error": "Soprano orchestrator is not connected to a running Soprano window (missing socket)."}).to_string(),
            true,
        );
    };

    let request = context.request(tool_name, arguments);
    let initial = match transport(endpoint, &request) {
        Ok(Some(Response::Ok { output })) => output,
        Ok(Some(Response::Error { error })) => return (json!({"error": error}).to_string(), true),
        Ok(None) | Err(_) => {
            return (
                json!({"error": "Timed out or failed communicating with the running Soprano app."})
                    .to_string(),
                true,
            );
        }
    };

    let wants_wait = matches!(tool_name, "delegate_task" | "task_send")
        && arguments.get("mode").and_then(Value::as_str) == Some("wait");
    if !wants_wait {
        return (initial, false);
    }

    let Ok(parsed) = serde_json::from_str::<Value>(&initial) else {
        return (initial, false);
    };
    let Some(task_id) = parsed.get("taskId").and_then(Value::as_str).map(str::to_owned) else {
        return (initial, false);
    };
    if is_terminal_status(parsed.get("status").and_then(Value::as_str)) {
        return (initial, false);
    }

    let timeout_ms =
        arguments.get("timeoutMs").and_then(Value::as_u64).unwrap_or(DEFAULT_WAIT_MS).clamp(500, MAX_WAIT_MS);
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let mut latest = initial;

    while Instant::now() < deadline {
        std::thread::sleep(WAIT_POLL_INTERVAL.min(deadline.saturating_duration_since(Instant::now())));
        let status_req = context.request("task_status", &json!({ "taskId": task_id }));
        match transport(endpoint, &status_req) {
            Ok(Some(Response::Ok { output })) => {
                latest = output.clone();
                if let Ok(status_json) = serde_json::from_str::<Value>(&output)
                    && is_terminal_status(status_json.get("status").and_then(Value::as_str))
                {
                    return (output, false);
                }
            }
            Ok(Some(Response::Error { error })) => return (json!({"error": error}).to_string(), true),
            Ok(None) | Err(_) => break,
        }
    }

    // Timeout does not cancel the child — mirror T3's semantics and annotate the response.
    if let Ok(mut status_json) = serde_json::from_str::<Value>(&latest)
        && let Some(obj) = status_json.as_object_mut()
    {
        obj.insert("timedOut".into(), Value::Bool(true));
        obj.insert(
            "note".into(),
            Value::String(
                "Wait timeout reached; the subagent is still running. You will be notified when it finishes or can check task_status later.".into(),
            ),
        );
        return (status_json.to_string(), false);
    }
    (latest, false)
}

fn is_terminal_status(status: Option<&str>) -> bool {
    matches!(status, Some("done" | "failed" | "stopped"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn mcp_server_answers_initialize_tools_list_and_forwards_calls() {
        let input = concat!(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05"}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"orchestrator_capabilities","arguments":{}}}"#,
            "\n"
        );
        let context = OrchestratorContext {
            endpoint: Some(Endpoint::new("/tmp/soprano-test.sock")),
            parent_pane_id: Some("pane-1".into()),
            parent_tab_id: Some("tab-1".into()),
            parent_cwd: Some("/work/repo".into()),
            parent_profile_id: Some("agy".into()),
        };
        let mut reader = Cursor::new(input.as_bytes());
        let mut output = Vec::new();
        let mut seen_requests = Vec::new();
        let code = serve_mcp(&mut reader, &mut output, &context, &mut |_, request| {
            seen_requests.push(request.clone());
            Ok(Some(Response::success(r#"{"providers":["claude-code","codex"]}"#)))
        });
        assert_eq!(code, 0);
        assert_eq!(seen_requests.len(), 1);
        let lines: Vec<Value> = String::from_utf8(output)
            .expect("utf8")
            .lines()
            .map(|l| serde_json::from_str(l).expect("json"))
            .collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0]["result"]["serverInfo"]["name"], "soprano-orchestrator");
        let tools = lines[1]["result"]["tools"].as_array().expect("tools");
        assert!(tools.iter().any(|t| t["name"] == "delegate_task"));
        assert!(tools.iter().any(|t| t["name"] == "task_send"));
        assert_eq!(lines[2]["result"]["isError"], false);
        assert!(lines[2]["result"]["content"][0]["text"].as_str().expect("text").contains("claude-code"));
    }

    #[test]
    fn context_prefers_cli_flags_over_environment_variables() {
        let env = HashMap::from([
            ("SOPRANO_SOCKET".into(), "/tmp/env.sock".into()),
            ("SOPRANO_PANE_ID".into(), "env-pane".into()),
            ("SOPRANO_TAB_ID".into(), "env-tab".into()),
        ]);
        let args: Vec<String> = [
            "--socket",
            "/tmp/flag.sock",
            "--parent-pane",
            "flag-pane",
            "--parent-tab",
            "flag-tab",
            "--parent-cwd",
            "/repo",
            "--parent-profile",
            "codex",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let ctx = OrchestratorContext::from_args_and_env(&args, &env);
        assert_eq!(ctx.endpoint.as_ref().map(Endpoint::as_str), Some("/tmp/flag.sock"));
        assert_eq!(ctx.parent_pane_id.as_deref(), Some("flag-pane"));
        assert_eq!(ctx.parent_tab_id.as_deref(), Some("flag-tab"));
        assert_eq!(ctx.parent_cwd.as_deref(), Some("/repo"));
        assert_eq!(ctx.parent_profile_id.as_deref(), Some("codex"));
    }
}
