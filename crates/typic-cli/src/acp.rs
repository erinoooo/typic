//! `typic acp`: an Agent Client Protocol v1 adapter over stdio.
//!
//! ACP is JSON-RPC 2.0 with newline-delimited frames. This adapter is deliberately thin: it
//! translates sessions, prompts, tool calls, plans and permissions to the Typic service. It does
//! not contain agent logic of its own, so every Typic client keeps the same behaviour.
//!
//! Editors launch `typic acp` as a subprocess. stdout carries protocol frames only; logs go to
//! stderr.

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::path::Path;
use std::sync::mpsc::{self, Sender};
use std::thread;

use serde_json::{Value, json};
use typic_protocol::client::{FrameReader, FrameWriter};
use typic_protocol::wire::{Request, ServerFrame, SessionEvent, SessionResult};

use crate::daemon;

const PROTOCOL_VERSION: u64 = 1;

enum Incoming {
    Client(Value),
    Service(String, ServerFrame),
    Closed,
}

struct Session {
    writer: FrameWriter,
    /// The client request id for the prompt currently running.
    busy: Option<Value>,
}

struct State {
    sessions: HashMap<String, Session>,
    /// (session id, service request id) -> client prompt request id.
    pending_service: HashMap<(String, u64), Value>,
    /// Client permission request id -> (session id, service request id).
    pending_permissions: HashMap<u64, (String, u64)>,
    next_id: u64,
}

pub fn run(socket: &Path) -> Result<(), String> {
    let (tx, rx) = mpsc::channel();
    spawn_stdin(tx.clone());
    let mut state = State {
        sessions: HashMap::new(),
        pending_service: HashMap::new(),
        pending_permissions: HashMap::new(),
        next_id: 1,
    };
    loop {
        match rx.recv() {
            Ok(Incoming::Client(value)) => {
                if let Err(error) = handle_client(socket, &mut state, value, &tx) {
                    eprintln!("typic acp: {error}");
                }
            }
            Ok(Incoming::Service(session_id, frame)) => {
                handle_service(&mut state, &session_id, frame);
            }
            Ok(Incoming::Closed) | Err(_) => return Ok(()),
        }
    }
}

fn spawn_stdin(tx: Sender<Incoming>) {
    thread::spawn(move || {
        let stdin = std::io::stdin();
        for line in stdin.lock().lines() {
            let Ok(line) = line else {
                break;
            };
            if line.trim().is_empty() {
                continue;
            }
            match serde_json::from_str::<Value>(&line) {
                Ok(value) => {
                    if tx.send(Incoming::Client(value)).is_err() {
                        return;
                    }
                }
                Err(error) => eprintln!("typic acp: bad JSON from client: {error}"),
            }
        }
        let _ = tx.send(Incoming::Closed);
    });
}

fn send(value: Value) {
    let mut stdout = std::io::stdout().lock();
    if serde_json::to_writer(&mut stdout, &value).is_ok() {
        let _ = stdout.write_all(b"\n");
        let _ = stdout.flush();
    }
}

fn respond(id: Value, result: Value) {
    send(json!({"jsonrpc": "2.0", "id": id, "result": result}));
}

fn rpc_error(id: Value, code: i64, message: &str) {
    send(json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}));
}

fn notify(method: &str, params: Value) {
    send(json!({"jsonrpc": "2.0", "method": method, "params": params}));
}

fn handle_client(
    socket: &Path,
    state: &mut State,
    value: Value,
    tx: &Sender<Incoming>,
) -> Result<(), String> {
    // A response to a permission request has no method.
    if value.get("method").is_none() {
        if let Some(id) = value.get("id").and_then(Value::as_u64) {
            handle_permission_response(state, id, value.get("result"));
        }
        return Ok(());
    }
    let method = value
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let id = value.get("id").cloned();
    let params = value.get("params").cloned().unwrap_or(Value::Null);
    match method {
        "initialize" => {
            if let Some(id) = id {
                respond(
                    id,
                    json!({
                        "protocolVersion": PROTOCOL_VERSION,
                        "agentCapabilities": {
                            "loadSession": false,
                            "promptCapabilities": {
                                "image": false,
                                "audio": false,
                                "embeddedContext": true
                            }
                        },
                        "agentInfo": {
                            "name": "typic",
                            "version": env!("CARGO_PKG_VERSION")
                        },
                        "authMethods": []
                    }),
                );
            }
        }
        "session/new" => {
            let Some(id) = id else { return Ok(()) };
            let cwd = params
                .get("cwd")
                .and_then(Value::as_str)
                .unwrap_or_default();
            match new_session(socket, cwd, tx) {
                Ok((session_id, session)) => {
                    state.sessions.insert(session_id.clone(), session);
                    respond(id, json!({"sessionId": session_id}));
                    notify(
                        "session/update",
                        json!({
                            "sessionId": session_id,
                            "update": {
                                "sessionUpdate": "available_commands_update",
                                "availableCommands": [
                                    {"name": "plan", "description": "Switch to read-only planning"},
                                    {"name": "build", "description": "Switch back to building"},
                                    {"name": "review", "description": "Review the current changes"},
                                    {"name": "diff", "description": "Show uncommitted changes"},
                                    {"name": "rewind", "description": "Undo the last turn and its files"},
                                    {"name": "compact", "description": "Summarise older turns"},
                                    {"name": "init", "description": "Write a starter AGENTS.md"}
                                ]
                            }
                        }),
                    );
                }
                Err(message) => rpc_error(id, -32000, &message),
            }
        }
        "session/prompt" => {
            let Some(id) = id else { return Ok(()) };
            let Some(session_id) = params.get("sessionId").and_then(Value::as_str) else {
                rpc_error(id, -32602, "missing sessionId");
                return Ok(());
            };
            let text = prompt_text(&params);
            let attachments = prompt_attachments(&params);
            if text.trim().is_empty() && attachments.is_empty() {
                rpc_error(id, -32602, "the prompt has no text");
                return Ok(());
            }
            let Some(session) = state.sessions.get_mut(session_id) else {
                rpc_error(id, -32001, "unknown session");
                return Ok(());
            };
            if session.busy.is_some() {
                rpc_error(id, -32002, "a prompt is already running in this session");
                return Ok(());
            }
            match session.writer.send(Request::SendMessage {
                session_id: session_id.to_owned(),
                text,
                attachments,
            }) {
                Ok(service_id) => {
                    session.busy = Some(id.clone());
                    state
                        .pending_service
                        .insert((session_id.to_owned(), service_id), id.clone());
                }
                Err(error) => rpc_error(id, -32000, &error.to_string()),
            }
        }
        "session/cancel" => {
            if let Some(session_id) = params.get("sessionId").and_then(Value::as_str) {
                if let Some(session) = state.sessions.get_mut(session_id) {
                    let _ = session.writer.send(Request::Cancel {
                        session_id: session_id.to_owned(),
                    });
                }
            }
        }
        "session/set_mode" => {
            let Some(id) = id else { return Ok(()) };
            let Some(session_id) = params.get("sessionId").and_then(Value::as_str) else {
                rpc_error(id, -32602, "missing sessionId");
                return Ok(());
            };
            let mode = params
                .get("modeId")
                .and_then(Value::as_str)
                .unwrap_or("build");
            let Some(session) = state.sessions.get_mut(session_id) else {
                rpc_error(id, -32001, "unknown session");
                return Ok(());
            };
            match session.writer.send(Request::SetSessionMode {
                session_id: session_id.to_owned(),
                mode: mode.to_owned(),
            }) {
                Ok(_) => respond(id, json!({})),
                Err(error) => rpc_error(id, -32000, &error.to_string()),
            }
        }
        "session/load" => {
            if let Some(id) = id {
                rpc_error(id, -32601, "session/load is not supported");
            }
        }
        other => {
            if let Some(id) = id {
                rpc_error(id, -32601, &format!("method `{other}` is not supported"));
            }
        }
    }
    Ok(())
}

fn new_session(
    socket: &Path,
    cwd: &str,
    tx: &Sender<Incoming>,
) -> Result<(String, Session), String> {
    if cwd.is_empty() {
        return Err("session/new needs a cwd".to_owned());
    }
    let mut client = daemon::connect_or_start(socket)?;
    let result: SessionResult = serde_json::from_value(
        client
            .call(Request::CreateSession {
                title: None,
                provider: None,
                model: None,
                workspace: Some(cwd.to_owned()),
            })
            .map_err(|e| e.to_string())?,
    )
    .map_err(|e| format!("unexpected create_session reply: {e}"))?;
    let session_id = result.session.id;
    client
        .call(Request::Subscribe {
            session_id: session_id.clone(),
        })
        .map_err(|e| e.to_string())?;
    let (reader, writer) = client.split();
    spawn_service_reader(session_id.clone(), reader, tx.clone());
    Ok((session_id, Session { writer, busy: None }))
}

fn spawn_service_reader(session_id: String, reader: FrameReader, tx: Sender<Incoming>) {
    thread::spawn(move || {
        let mut reader = reader;
        loop {
            match reader.next_frame() {
                Ok(Some(frame)) => {
                    if tx
                        .send(Incoming::Service(session_id.clone(), frame))
                        .is_err()
                    {
                        return;
                    }
                }
                Ok(None) | Err(_) => {
                    let _ = tx.send(Incoming::Closed);
                    return;
                }
            }
        }
    });
}

fn prompt_text(params: &Value) -> String {
    let mut text = String::new();
    if let Some(blocks) = params.get("prompt").and_then(Value::as_array) {
        for block in blocks {
            match block.get("type").and_then(Value::as_str) {
                Some("text") => {
                    if let Some(part) = block.get("text").and_then(Value::as_str) {
                        text.push_str(part);
                    }
                }
                Some("resource_link") => {
                    if let Some(uri) = block.get("uri").and_then(Value::as_str) {
                        if let Some(path) = uri.strip_prefix("file://") {
                            if !text.is_empty() && !text.ends_with(char::is_whitespace) {
                                text.push(' ');
                            }
                            text.push('@');
                            text.push_str(path);
                            text.push(' ');
                        }
                    }
                }
                _ => {}
            }
        }
    }
    text
}

fn prompt_attachments(params: &Value) -> Vec<typic_protocol::wire::Attachment> {
    let mut out = Vec::new();
    if let Some(blocks) = params.get("prompt").and_then(Value::as_array) {
        for block in blocks {
            if block.get("type").and_then(Value::as_str) != Some("resource_link") {
                continue;
            }
            let Some(uri) = block.get("uri").and_then(Value::as_str) else {
                continue;
            };
            let Some(path) = uri.strip_prefix("file://") else {
                continue;
            };
            let lower = path.to_ascii_lowercase();
            if [".png", ".jpg", ".jpeg", ".gif", ".webp", ".pdf"]
                .iter()
                .any(|ext| lower.ends_with(ext))
            {
                out.push(typic_protocol::wire::Attachment {
                    path: path.to_owned(),
                });
            }
        }
    }
    out
}

fn handle_service(state: &mut State, session_id: &str, frame: ServerFrame) {
    let ServerFrame::Event { event, .. } = frame else {
        if let ServerFrame::Response {
            id,
            error: Some(error),
            ..
        } = frame
        {
            if let Some(client_id) = state.pending_service.remove(&(session_id.to_owned(), id)) {
                if let Some(session) = state.sessions.get_mut(session_id) {
                    session.busy = None;
                }
                rpc_error(client_id, -32000, &error.message);
            }
        }
        return;
    };
    match event {
        SessionEvent::TextDelta { text } => update(
            session_id,
            json!({
                "sessionUpdate": "agent_message_chunk",
                "content": {"type": "text", "text": text}
            }),
        ),
        SessionEvent::ReasoningDelta { text } => update(
            session_id,
            json!({
                "sessionUpdate": "agent_thought_chunk",
                "content": {"type": "text", "text": text}
            }),
        ),
        SessionEvent::ToolCallStarted {
            call_id,
            tool,
            arguments,
        } => update(
            session_id,
            json!({
                "sessionUpdate": "tool_call",
                "toolCallId": call_id,
                "title": format!("{tool} {arguments}"),
                "kind": tool_kind(&tool),
                "status": "in_progress"
            }),
        ),
        SessionEvent::ToolCallFinished {
            call_id,
            tool,
            is_error,
            output,
        } => update(
            session_id,
            json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": call_id,
                "title": tool,
                "status": if is_error { "failed" } else { "completed" },
                "content": [{"type": "content", "content": {"type": "text", "text": output}}]
            }),
        ),
        SessionEvent::PlanUpdated { steps } => update(
            session_id,
            json!({
                "sessionUpdate": "plan",
                "entries": steps.into_iter().map(|step| json!({
                    "content": step.text,
                    "status": step.status,
                    "priority": "medium"
                })).collect::<Vec<_>>()
            }),
        ),
        SessionEvent::PermissionRequested {
            request_id,
            call_id,
            tool,
            capability,
            summary,
            preview,
        } => {
            let id = state.next_id;
            state.next_id += 1;
            state
                .pending_permissions
                .insert(id, (session_id.to_owned(), request_id));
            let mut title = format!("{summary} ({capability})");
            if let Some(preview) = preview {
                title.push_str("\n\n");
                title.push_str(&crate::format::clean_terminal(&preview));
            }
            send(json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "session/request_permission",
                "params": {
                    "sessionId": session_id,
                    "toolCall": {
                        "toolCallId": call_id,
                        "title": title,
                        "kind": tool_kind(&tool),
                        "status": "pending"
                    },
                    "options": [
                        {"optionId": "allow_once", "name": "Allow", "kind": "allow_once"},
                        {"optionId": "allow_always", "name": "Always allow this kind", "kind": "allow_always"},
                        {"optionId": "reject_once", "name": "Reject", "kind": "reject_once"}
                    ]
                }
            }));
        }
        SessionEvent::TurnFinished { outcome, message } => {
            update(
                session_id,
                json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": ""}}),
            );
            state
                .pending_service
                .retain(|(pending_session, _), _| pending_session != session_id);
            let client_id = state
                .sessions
                .get_mut(session_id)
                .and_then(|session| session.busy.take());
            if let Some(client_id) = client_id {
                let stop = match outcome.as_str() {
                    "completed" | "max_iterations" => "end_turn",
                    "cancelled" => "cancelled",
                    _ => "refusal",
                };
                respond(client_id, json!({"stopReason": stop}));
                if let Some(message) = message {
                    update(
                        session_id,
                        json!({
                            "sessionUpdate": "agent_message_chunk",
                            "content": {"type": "text", "text": format!("\n{message}")}
                        }),
                    );
                }
            }
        }
        _ => {}
    }
    // Tool updates use a helper because the update envelope is always the same.
    fn update(session_id: &str, update: Value) {
        notify(
            "session/update",
            json!({"sessionId": session_id, "update": update}),
        );
    }
}

fn handle_permission_response(state: &mut State, id: u64, result: Option<&Value>) {
    let Some((session_id, request_id)) = state.pending_permissions.remove(&id) else {
        return;
    };
    let selected = result
        .and_then(|result| result.get("outcome"))
        .and_then(|outcome| outcome.get("optionId"))
        .and_then(Value::as_str)
        .unwrap_or("reject_once");
    let allow = matches!(selected, "allow_once" | "allow_always");
    let remember = selected == "allow_always";
    if let Some(session) = state.sessions.get_mut(&session_id) {
        let _ = session.writer.send(Request::PermissionReply {
            session_id,
            request_id,
            allow,
            remember,
        });
    }
}

fn tool_kind(tool: &str) -> &'static str {
    match tool {
        "read_file" | "list_dir" | "grep" | "glob" => "read",
        "write_file" | "edit_file" | "apply_patch" => "edit",
        "exec" => "execute",
        _ => "other",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_blocks_become_text_and_file_mentions() {
        let params = serde_json::json!({
            "prompt": [
                {"type": "text", "text": "Explain "},
                {"type": "resource_link", "uri": "file:///tmp/work/src/main.rs"}
            ]
        });
        assert_eq!(prompt_text(&params), "Explain @/tmp/work/src/main.rs ");
    }

    #[test]
    fn tools_map_to_acp_kinds() {
        assert_eq!(tool_kind("read_file"), "read");
        assert_eq!(tool_kind("edit_file"), "edit");
        assert_eq!(tool_kind("exec"), "execute");
        assert_eq!(tool_kind("task"), "other");
    }
}
