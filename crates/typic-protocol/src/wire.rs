//! Message definitions for protocol version 1.
//!
//! Client → service frames carry a numeric `id` and a `method`; the service answers each with
//! exactly one `response` frame bearing the same `id`. Session activity is pushed as `event`
//! frames to every client subscribed to the session.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A request from a client. `id` is chosen by the client and echoed in the response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ClientFrame {
    pub id: u64,
    #[serde(flatten)]
    pub request: Request,
}

/// Every operation a client can ask the service to perform.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "method", rename_all = "snake_case")]
pub enum Request {
    /// Must be the first request on a connection.
    Hello {
        protocol_version: u32,
        client: String,
    },
    /// Service-wide information: versions, providers, tools, sandbox, load.
    Status,
    ListSessions,
    /// Starts a chat. `workspace` is the folder the chat's file and command tools are confined
    /// to; it defaults to the service's default folder and must exist.
    CreateSession {
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        provider: Option<String>,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        workspace: Option<String>,
    },
    GetSession {
        session_id: String,
    },
    /// Returns a page of history. Fails with `busy` while a turn is writing to the session.
    GetHistory {
        session_id: String,
        /// Index of the first message to return. Default 0.
        #[serde(default)]
        offset: usize,
        /// Most messages to return. The service may return fewer to bound frame size.
        #[serde(default)]
        limit: Option<usize>,
    },
    DeleteSession {
        session_id: String,
    },
    /// Takes back the most recent file change made in the chat. Refused while a turn runs.
    Undo {
        session_id: String,
    },
    /// Finds chats whose messages contain `query`, ignoring case.
    SearchChats {
        query: String,
    },
    /// Changes what commands may reach on the network: `off`, `trusted` or `full`.
    SetNetwork {
        mode: String,
    },
    /// Forgets the approvals given for the folder of a chat ("always").
    ForgetApprovals {
        session_id: String,
    },
    /// Starts receiving `event` frames for the session on this connection.
    Subscribe {
        session_id: String,
    },
    Unsubscribe {
        session_id: String,
    },
    /// Starts a turn. The response confirms acceptance; progress arrives as events.
    SendMessage {
        session_id: String,
        text: String,
        /// Files inside the workspace to attach to this message, by path.
        #[serde(default)]
        attachments: Vec<Attachment>,
    },
    /// Renames a chat. The new title is persisted and broadcast to every client.
    RenameSession {
        session_id: String,
        title: String,
    },
    /// Switches a chat to another configured provider/model without losing its history.
    SetSessionModel {
        session_id: String,
        provider: String,
        model: String,
    },
    /// Changes what a chat is allowed to do: `build`, `plan` or `review`.
    SetSessionMode {
        session_id: String,
        mode: String,
    },
    /// Copies a chat's history into a new session. The original is untouched.
    ForkSession {
        session_id: String,
        #[serde(default)]
        title: Option<String>,
    },
    /// Takes a chat back to a previous turn. With no `message_index`, the most recent turn is
    /// removed. `files` also restores file changes made since that turn.
    RewindSession {
        session_id: String,
        #[serde(default)]
        message_index: Option<usize>,
        #[serde(default = "default_true")]
        files: bool,
    },
    /// Returns the uncommitted Git diff for the chat's folder, bounded.
    Diff {
        session_id: String,
    },
    /// Summarises the conversation now, regardless of the automatic threshold.
    CompactSession {
        session_id: String,
    },
    /// Returns structured tool/approval records for a chat, newest first.
    Audit {
        session_id: String,
        #[serde(default)]
        limit: Option<usize>,
    },
    /// Returns the ordered permission rules currently in force.
    Rules,
    /// Restores the messages and files removed by the most recent rewind.
    RedoSession {
        session_id: String,
    },
    /// Requests cancellation of the session's active turn, if any.
    Cancel {
        session_id: String,
    },
    /// Answers a `permission_requested` event. With `remember`, an approval also covers later
    /// actions of the same capability in this session.
    PermissionReply {
        session_id: String,
        request_id: u64,
        allow: bool,
        #[serde(default)]
        remember: bool,
    },
    /// Stops the service after the reply has been sent. Sessions are saved as they go.
    Shutdown,
}

/// Frames sent by the service.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerFrame {
    /// Reply to the request with the same `id`. Exactly one of `result` / `error` is set.
    Response {
        id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        result: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<ErrorBody>,
    },
    /// Session activity. `seq` increases with each event the service produces for the session.
    /// It is not a global counter, so clients should not assume where it starts.
    Event {
        session_id: String,
        seq: u64,
        event: SessionEvent,
    },
}

impl ServerFrame {
    pub fn ok(id: u64, result: Value) -> Self {
        ServerFrame::Response {
            id,
            result: Some(result),
            error: None,
        }
    }

    pub fn err(id: u64, code: &str, message: impl Into<String>) -> Self {
        ServerFrame::Response {
            id,
            result: None,
            error: Some(ErrorBody {
                code: code.to_owned(),
                message: message.into(),
            }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ErrorBody {
    pub code: String,
    pub message: String,
}

/// Activity within a session, as observed by clients.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SessionEvent {
    TurnStarted,
    /// Part of the answer.
    TextDelta {
        text: String,
    },
    /// Part of the model's reasoning, when the model exposes it.
    ReasoningDelta {
        text: String,
    },
    ToolCallStarted {
        call_id: String,
        tool: String,
        /// Previewed when long.
        arguments: String,
    },
    /// `output` is previewed when long. A refused call has an `output` that starts with
    /// `blocked: ` and never reached the approval step.
    ToolCallFinished {
        call_id: String,
        tool: String,
        is_error: bool,
        output: String,
    },
    PermissionRequested {
        request_id: u64,
        call_id: String,
        tool: String,
        capability: String,
        summary: String,
        /// What the call would change, when the tool can show it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        preview: Option<String>,
    },
    PermissionResolved {
        request_id: u64,
        allowed: bool,
    },
    /// The agent's current task plan, updated as it works.
    PlanUpdated {
        steps: Vec<PlanStep>,
    },
    /// A chat was renamed, possibly by another client.
    SessionRenamed {
        title: String,
    },
    /// The model used by this chat changed.
    ModelChanged {
        provider: String,
        model: String,
    },
    /// The chat's behaviour mode changed.
    ModeChanged {
        mode: String,
    },
    /// A rewind restored files and/or removed messages.
    RevertCommitted {
        to_message: usize,
        files: Vec<String>,
    },
    /// A redo restored the messages and files removed by a rewind.
    RedoCommitted {
        restored_messages: usize,
        files: Vec<String>,
    },
    /// The chat's running cost changed.
    CostUpdated {
        cost_usd: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        budget_usd: Option<f64>,
        /// True when the chat crossed 80% of its budget.
        warning: bool,
    },
    /// Timing and token counts for one model response. Sent once per response.
    ModelCall {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ttft_ms: Option<u64>,
        total_ms: u64,
        input_tokens: u64,
        output_tokens: u64,
        /// True when the token counts are estimates rather than the provider's own figures.
        estimated: bool,
    },
    /// `outcome` is one of `completed`, `cancelled`, `max_iterations`, `failed`.
    TurnFinished {
        outcome: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
}

/// A file attached to a user message, named by its path inside the workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Attachment {
    pub path: String,
}

/// A file name shown in history, without the bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AttachmentInfo {
    pub name: String,
    pub mime: String,
}

/// One step in the plan the agent maintains for a task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PlanStep {
    pub text: String,
    pub status: String,
}

/// A session as presented to clients.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SessionInfo {
    pub id: String,
    pub title: Option<String>,
    pub provider: String,
    pub model: String,
    pub created_ms: u64,
    /// The folder the chat is confined to.
    pub workspace: String,
    /// The model's context window in tokens, when the settings say what it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    /// Price per million input tokens, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_price: Option<f64>,
    /// Price per million output tokens, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_price: Option<f64>,
    /// What this chat has cost so far, in US dollars.
    #[serde(default)]
    pub cost_usd: f64,
    /// The chat's cost cap, when one is configured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_usd: Option<f64>,
    /// `build`, `plan` or `review`.
    #[serde(default = "default_mode")]
    pub mode: String,
    /// The agent's current plan, if it has one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plan: Vec<PlanStep>,
    /// The session this one was forked from, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    /// True while a turn is running in this session.
    pub busy: bool,
}

fn default_mode() -> String {
    "build".to_owned()
}

fn default_true() -> bool {
    true
}

/// Timing and token counts for one model response.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ModelStats {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttft_ms: Option<u64>,
    pub total_ms: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    #[serde(default)]
    pub estimated: bool,
}

/// A conversation message as presented to clients.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "role", rename_all = "snake_case")]
pub enum Message {
    System {
        content: String,
    },
    User {
        content: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<AttachmentInfo>,
    },
    Assistant {
        content: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        reasoning: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        tool_calls: Vec<ToolCall>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stats: Option<ModelStats>,
    },
    Tool {
        call_id: String,
        name: String,
        content: String,
        is_error: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

// ---- Result payloads -------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct HelloResult {
    pub protocol_version: u32,
    pub service_version: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StatusResult {
    pub service_version: String,
    pub protocol_version: u32,
    pub active_turns: usize,
    pub max_concurrent_turns: usize,
    pub default_provider: String,
    pub providers: Vec<String>,
    pub tools: Vec<String>,
    /// Whether commands run in a sandbox, and if not, why not.
    pub sandbox: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SessionListResult {
    pub sessions: Vec<SessionInfo>,
}

/// One chat that matched a search, with a short piece of the message that matched.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SearchHit {
    pub session_id: String,
    pub title: Option<String>,
    pub workspace: String,
    pub snippet: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SearchResult {
    pub hits: Vec<SearchHit>,
}

/// The network mode now in force, and the sandbox sentence that describes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NetworkResult {
    pub mode: String,
    pub sandbox: String,
}

/// The file an undo restored, or `null` when there was nothing to undo.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct UndoResult {
    pub path: Option<String>,
}

/// The outcome of a rewind.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RewindResult {
    /// The first message kept; the chat now ends here.
    pub to_message: usize,
    /// Files restored, relative to the workspace where possible.
    pub files: Vec<String>,
}

/// Audit records for a chat.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AuditResult {
    pub records: Vec<Value>,
}

/// The outcome of a redo.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RedoResult {
    pub restored_messages: usize,
    pub files: Vec<String>,
}

/// The permission rules in force.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RulesResult {
    pub rules: Vec<Value>,
}

/// A bounded diff for the chat's folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DiffResult {
    pub diff: String,
    /// True when the folder is not a Git repository or Git is unavailable.
    pub unavailable: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SessionResult {
    pub session: SessionInfo,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct HistoryResult {
    pub session_id: String,
    /// Messages in the session at the time of the request.
    pub total: usize,
    pub offset: usize,
    pub messages: Vec<Message>,
    /// Offset of the next page, or `None` when this page reaches the end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CancelResult {
    /// False when there was no active turn to cancel.
    pub cancelled: bool,
}

/// Result for requests with nothing to report.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Empty {}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn client_frame_uses_flat_method_layout() {
        let frame = ClientFrame {
            id: 7,
            request: Request::SendMessage {
                session_id: "abc".into(),
                text: "hi".into(),
                attachments: Vec::new(),
            },
        };
        let value = serde_json::to_value(&frame).unwrap();
        assert_eq!(
            value,
            json!({"id": 7, "method": "send_message", "session_id": "abc", "text": "hi", "attachments": []})
        );
        let back: ClientFrame = serde_json::from_value(value).unwrap();
        assert_eq!(back, frame);
    }

    #[test]
    fn optional_create_fields_default_to_none() {
        let frame: ClientFrame =
            serde_json::from_value(json!({"id": 1, "method": "create_session"})).unwrap();
        assert_eq!(
            frame.request,
            Request::CreateSession {
                title: None,
                provider: None,
                model: None,
                workspace: None,
            }
        );
    }

    #[test]
    fn events_are_tagged_by_type() {
        let frame = ServerFrame::Event {
            session_id: "s".into(),
            seq: 3,
            event: SessionEvent::TextDelta { text: "x".into() },
        };
        assert_eq!(
            serde_json::to_value(&frame).unwrap(),
            json!({"type": "event", "session_id": "s", "seq": 3,
                   "event": {"type": "text_delta", "text": "x"}})
        );
    }

    #[test]
    fn model_calls_carry_timing_and_tokens() {
        let event = SessionEvent::ModelCall {
            ttft_ms: Some(412),
            total_ms: 1900,
            input_tokens: 1200,
            output_tokens: 300,
            estimated: false,
        };
        assert_eq!(
            serde_json::to_value(&event).unwrap(),
            json!({"type": "model_call", "ttft_ms": 412, "total_ms": 1900,
                   "input_tokens": 1200, "output_tokens": 300, "estimated": false})
        );
    }

    #[test]
    fn responses_carry_either_result_or_error() {
        let ok = serde_json::to_value(ServerFrame::ok(1, json!({"a": 1}))).unwrap();
        assert_eq!(ok, json!({"type": "response", "id": 1, "result": {"a": 1}}));
        let err = serde_json::to_value(ServerFrame::err(2, "busy", "nope")).unwrap();
        assert_eq!(
            err,
            json!({"type": "response", "id": 2, "error": {"code": "busy", "message": "nope"}})
        );
    }
}
