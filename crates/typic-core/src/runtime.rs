//! The turn loop: ask the model, run the tools it requests, repeat until done.

use std::cell::Cell;
use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::cancel::CancelToken;
use crate::event::{Event, TurnOutcome};
use crate::message::{Message, ModelStats, ToolCall, Usage};
use crate::permission::{Capability, Mode, PermissionPolicy, PermissionRequest};
use crate::provider::{CompletionRequest, CompletionResponse, Delta, Provider, ProviderError};
use crate::session::Session;
use crate::skills;
use crate::tool::{ToolContext, ToolRegistry, truncate_chars};

/// Bounds that keep a turn from running away or exhausting memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Model round-trips allowed in one turn.
    pub max_iterations: u32,
    /// Largest tool result kept in history, in bytes.
    pub max_tool_output_bytes: usize,
    /// Approximate bytes of history sent to the model per request.
    pub context_budget_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_iterations: 25,
            max_tool_output_bytes: 32 * 1024,
            context_budget_bytes: 512 * 1024,
        }
    }
}

/// The embedding application's side of a turn.
///
/// Methods are called synchronously from the turn's thread. Implementations should
/// return quickly; `request_permission` is the one place a turn may legitimately wait.
pub trait Host {
    /// Receives progress as it happens.
    fn on_event(&self, event: Event);

    /// Called before each message is added to history. An error aborts the turn, so
    /// history never gets ahead of what was durably recorded.
    fn on_message(&self, message: &Message) -> Result<(), String>;

    /// Returns whether the user allowed the call. Must return `false` when no one can
    /// answer, and when `cancel` is set.
    fn request_permission(&self, request: &PermissionRequest, cancel: &CancelToken) -> bool;

    /// Where file changes are recorded for undo. Hosts that keep no undo history return `None`.
    fn undo_log(&self) -> Option<&dyn crate::undo::UndoLog> {
        None
    }

    /// Replaces the session's plan. The default ignores plans, for hosts that do not show one.
    fn update_plan(&self, _steps: Vec<crate::session::PlanStep>) -> Result<(), String> {
        Ok(())
    }

    /// Runs a read-only research subagent and returns its summary. Hosts without child
    /// sessions return an error.
    fn spawn_agent(&self, _description: &str, _prompt: &str) -> Result<String, String> {
        Err("this host does not support subagents".to_owned())
    }

    /// Runs a lifecycle hook. `pre_tool` returning an error blocks the call; other events are
    /// advisory. Hosts without hooks return `Ok(None)`.
    fn run_hook(&self, _event: &str, _payload: Value) -> Result<Option<String>, String> {
        Ok(None)
    }

    /// Starts a background command and returns its job id.
    fn start_job(&self, _command: &str, _timeout_secs: u64) -> Result<String, String> {
        Err("this host does not support background jobs".to_owned())
    }

    /// Returns the status and output of a job.
    fn job_output(&self, _id: &str) -> Result<Option<(String, String)>, String> {
        Ok(None)
    }

    /// Stops a job.
    fn job_kill(&self, _id: &str) -> Result<bool, String> {
        Ok(false)
    }

    /// Lists jobs as text.
    fn job_list(&self) -> Result<String, String> {
        Ok(String::new())
    }

    /// Returns diagnostics for one file, or `None` when no language server handles it.
    fn diagnostics(&self, _path: &str) -> Result<Option<String>, String> {
        Ok(None)
    }
}

/// Executes turns. It is provider-agnostic: the provider and model are supplied per turn,
/// so one runtime can serve many sessions that each use different models. Each session
/// carries its own folder, which every tool call is confined to.
pub struct Runtime {
    tools: ToolRegistry,
    policy: PermissionPolicy,
    limits: Limits,
    skill_folders: Vec<std::path::PathBuf>,
    hidden_paths: Vec<std::path::PathBuf>,
}

impl Clone for Runtime {
    fn clone(&self) -> Self {
        Self {
            tools: self.tools.clone(),
            policy: self.policy.clone(),
            limits: self.limits,
            skill_folders: self.skill_folders.clone(),
            hidden_paths: self.hidden_paths.clone(),
        }
    }
}

impl Runtime {
    pub fn new(tools: ToolRegistry, policy: PermissionPolicy, limits: Limits) -> Self {
        Self {
            tools,
            policy,
            limits,
            skill_folders: Vec::new(),
            hidden_paths: Vec::new(),
        }
    }

    /// Folders, besides each chat's own, where skills are looked for.
    pub fn with_skill_folders(mut self, folders: Vec<std::path::PathBuf>) -> Self {
        self.skill_folders = folders;
        self
    }

    /// Paths tools must not read or write even when they are inside the workspace.
    pub fn with_hidden_paths(mut self, paths: Vec<std::path::PathBuf>) -> Self {
        self.hidden_paths = paths;
        self
    }

    /// The tool specs a model may see in a mode. Read-only modes hide write and exec tools
    /// entirely, instead of offering calls the runtime will refuse.
    fn specs_for(&self, mode: crate::session::AgentMode) -> Vec<crate::tool::ToolSpec> {
        self.tools
            .specs()
            .iter()
            .filter(|spec| {
                if !mode.is_read_only() {
                    return true;
                }
                self.tools
                    .get(&spec.name)
                    .is_some_and(|tool| tool.capability() == Capability::FsRead)
            })
            .cloned()
            .collect()
    }

    /// A copy of this runtime with a different permission policy.
    pub fn with_policy(&self, policy: PermissionPolicy) -> Self {
        let mut clone = self.clone();
        clone.policy = policy;
        clone
    }

    /// A copy of this runtime with different turn limits, used when a session's model has a
    /// smaller or larger context window than the service default.
    pub fn with_limits(&self, limits: Limits) -> Self {
        let mut clone = self.clone();
        clone.limits = limits;
        clone
    }

    /// Summarises the conversation so far when it has grown past its share of the context
    /// budget. The summary is recorded as a message, so later turns send it in place of the older
    /// messages. A failed summary is skipped: the turn then simply carries on with full history.
    fn compact_if_needed(
        &self,
        session: &mut Session,
        provider: &dyn Provider,
        model: &str,
        host: &dyn Host,
        cancel: &CancelToken,
        force: bool,
    ) {
        if cancel.is_cancelled() {
            return;
        }
        let from = summary_index(&session.messages).map_or(0, |index| index + 1);
        let pending = &session.messages[from..];
        if pending.is_empty() {
            return;
        }
        let bytes: usize = pending.iter().map(Message::approx_bytes).sum();
        let budget = self.limits.context_budget_bytes;
        if !force
            && (pending.len() < COMPACT_MIN_MESSAGES
                || bytes * COMPACT_SHARE.1 < budget * COMPACT_SHARE.0)
        {
            return;
        }
        let mut text = String::new();
        if let Some(index) = summary_index(&session.messages) {
            text.push_str("Earlier summary:\n");
            text.push_str(&summary_text(&session.messages[index]));
            text.push('\n');
        }
        text.push_str(&transcript(pending, budget / 2));
        let request_messages = [Message::User {
            content: text,
            attachments: Vec::new(),
        }];
        let request = CompletionRequest {
            model,
            session_id: &session.meta.id,
            system: Some(SUMMARY_INSTRUCTIONS),
            messages: &request_messages,
            tools: &[],
        };
        let mut ignore = |_: Delta<'_>| {};
        let Ok(response) = provider.complete(&request, &mut ignore, cancel) else {
            return;
        };
        let summary = response.content.trim();
        if summary.is_empty() {
            return;
        }
        // A provider that ignores the instruction must not put an unbounded summary into
        // every later system prompt.
        let summary: String = summary.chars().take(64 * 1024).collect();
        let _ = commit(
            session,
            host,
            Message::System {
                content: format!("{SUMMARY_PREFIX}{summary}"),
            },
        );
    }

    pub fn tools(&self) -> &ToolRegistry {
        &self.tools
    }

    pub fn policy(&self) -> &PermissionPolicy {
        &self.policy
    }

    pub fn limits(&self) -> Limits {
        self.limits
    }

    /// Summarises the conversation now, regardless of the usual threshold. The host records the
    /// summary as a message, so it survives a restart.
    pub fn compact_now(
        &self,
        session: &mut Session,
        provider: &dyn Provider,
        model: &str,
        host: &dyn Host,
        cancel: &CancelToken,
    ) {
        self.compact_if_needed(session, provider, model, host, cancel, true);
    }

    /// Runs one user turn to completion.
    ///
    /// The user's input is committed first, so it survives even if the turn fails
    /// later. Every tool call in the history is answered by a tool message, including
    /// calls skipped by cancellation, so the history stays valid for the next turn.
    pub fn run_turn(
        &self,
        session: &mut Session,
        input: &str,
        provider: &dyn Provider,
        model: &str,
        host: &dyn Host,
        cancel: &CancelToken,
    ) -> TurnOutcome {
        self.run_turn_with_attachments(session, input, Vec::new(), provider, model, host, cancel)
    }

    /// Runs a turn with files attached to the user's message.
    #[allow(clippy::too_many_arguments)]
    pub fn run_turn_with_attachments(
        &self,
        session: &mut Session,
        input: &str,
        attachments: Vec<crate::message::Attachment>,
        provider: &dyn Provider,
        model: &str,
        host: &dyn Host,
        cancel: &CancelToken,
    ) -> TurnOutcome {
        let workspace = session.meta.workspace.clone();
        if !workspace.is_absolute() || workspace.parent().is_none() {
            return TurnOutcome::Failed("this chat names an unusable workspace folder".to_owned());
        }
        if self
            .hidden_paths
            .iter()
            .any(|hidden| workspace.starts_with(hidden))
        {
            return TurnOutcome::Failed(
                "this chat's workspace is inside a folder kept private by the host".to_owned(),
            );
        }
        if ["/proc", "/sys", "/dev", "/etc", "/boot", "/run"]
            .iter()
            .any(|reserved| {
                let reserved = Path::new(reserved);
                workspace == reserved || workspace.starts_with(reserved)
            })
        {
            return TurnOutcome::Failed(
                "this chat's workspace is a system folder Typic will not use".to_owned(),
            );
        }
        // Summarising happens before the new message is added, so the summary sits in front of
        // it and the assistant sees both.
        self.compact_if_needed(session, provider, model, host, cancel, false);
        if let Err(e) = commit(
            session,
            host,
            Message::User {
                content: input.to_owned(),
                attachments,
            },
        ) {
            return TurnOutcome::Failed(e);
        }

        // Project rules and the skill index are the same for every model call in the turn.
        let instructions = crate::instructions::discover(&workspace, None);
        let instructions = (!instructions.is_empty()).then_some(instructions.text);
        let skills = skills::index(&skills::discover(&skills::folders(
            &workspace,
            &self.skill_folders,
        )));
        let tool_specs = self.specs_for(session.meta.mode);

        for _ in 0..self.limits.max_iterations {
            if cancel.is_cancelled() {
                return TurnOutcome::Cancelled;
            }

            let (summary, from) = match summary_index(&session.messages) {
                Some(index) => (Some(summary_text(&session.messages[index])), index + 1),
                None => (None, 0),
            };
            let start =
                from + context_start(&session.messages[from..], self.limits.context_budget_bytes);
            let system = system_text(
                session.meta.system_prompt.as_deref(),
                instructions.as_deref(),
                &skills,
                summary.as_deref(),
            );
            let sent_bytes = session.messages[start..]
                .iter()
                .map(Message::approx_bytes)
                .sum::<usize>()
                + system.as_deref().map_or(0, str::len);

            let started = Instant::now();
            let first_output: Cell<Option<Duration>> = Cell::new(None);
            let response = {
                let request = CompletionRequest {
                    model,
                    session_id: &session.meta.id,
                    system: system.as_deref(),
                    messages: &session.messages[start..],
                    tools: &tool_specs,
                };
                let mut on_delta = |delta: Delta<'_>| {
                    if first_output.get().is_none() {
                        first_output.set(Some(started.elapsed()));
                    }
                    match delta {
                        Delta::Text(text) => host.on_event(Event::TextDelta(text.to_owned())),
                        Delta::Reasoning(text) => {
                            host.on_event(Event::ReasoningDelta(text.to_owned()))
                        }
                    }
                };
                provider.complete(&request, &mut on_delta, cancel)
            };
            let total = started.elapsed();

            let response = match response {
                Ok(response) => response,
                Err(ProviderError::Cancelled) => return TurnOutcome::Cancelled,
                Err(error) => return TurnOutcome::Failed(error.to_string()),
            };

            let stats = model_stats(&response, sent_bytes, first_output.get(), total);
            host.on_event(Event::ModelCall(stats));
            if let Err(message) = check_tool_calls(&response.tool_calls) {
                return TurnOutcome::Failed(message);
            }

            let CompletionResponse {
                content,
                reasoning,
                tool_calls,
                ..
            } = response;
            let assistant = Message::Assistant {
                content,
                reasoning,
                tool_calls: tool_calls.clone(),
                stats: Some(stats),
            };
            if let Err(e) = commit(session, host, assistant) {
                return TurnOutcome::Failed(e);
            }

            if tool_calls.is_empty() {
                let _ = host.run_hook(
                    "stop",
                    serde_json::json!({
                        "session_id": session.meta.id,
                        "workspace": workspace,
                    }),
                );
                return TurnOutcome::Completed;
            }

            for call in &tool_calls {
                if let Err(e) = self.run_tool_call(session, call, &workspace, host, cancel) {
                    return TurnOutcome::Failed(e);
                }
            }
        }

        TurnOutcome::MaxIterations
    }

    fn run_tool_call(
        &self,
        session: &mut Session,
        call: &ToolCall,
        workspace: &Path,
        host: &dyn Host,
        cancel: &CancelToken,
    ) -> Result<(), String> {
        host.on_event(Event::ToolCallStarted {
            call_id: call.id.clone(),
            tool: call.name.clone(),
            arguments: call.arguments.clone(),
        });

        let hook_payload = serde_json::json!({
            "session_id": session.meta.id,
            "workspace": workspace,
            "tool": call.name,
            "arguments": call.arguments,
        });
        let (content, is_error) =
            if let Err(reason) = host.run_hook("pre_tool", hook_payload.clone()) {
                (reason, true)
            } else if cancel.is_cancelled() {
                ("skipped: the turn was cancelled".to_owned(), true)
            } else {
                let mode = session.meta.mode;
                self.execute(call, workspace, host, cancel, mode)
            };
        let _ = host.run_hook(
            "post_tool",
            serde_json::json!({
                "session_id": session.meta.id,
                "workspace": workspace,
                "tool": call.name,
                "arguments": call.arguments,
                "output": content,
                "is_error": is_error,
            }),
        );
        let content = truncate_output(content, self.limits.max_tool_output_bytes);

        host.on_event(Event::ToolCallFinished {
            call_id: call.id.clone(),
            tool: call.name.clone(),
            is_error,
            output: content.clone(),
        });

        commit(
            session,
            host,
            Message::Tool {
                call_id: call.id.clone(),
                name: call.name.clone(),
                content,
                is_error,
            },
        )
    }

    /// Checks the call, asks for permission when the policy says so, and runs it.
    /// Returns the result text and whether it is an error.
    fn execute(
        &self,
        call: &ToolCall,
        workspace: &Path,
        host: &dyn Host,
        cancel: &CancelToken,
        mode: crate::session::AgentMode,
    ) -> (String, bool) {
        let Some(tool) = self.tools.get(&call.name) else {
            return (format!("unknown tool `{}`", call.name), true);
        };

        let arguments: Value = if call.arguments.trim().is_empty() {
            Value::Object(Default::default())
        } else {
            match serde_json::from_str(&call.arguments) {
                Ok(value) => value,
                Err(e) => return (format!("arguments are not valid JSON: {e}"), true),
            }
        };
        if !arguments.is_object() {
            return ("arguments must be a JSON object".to_owned(), true);
        }

        let ctx = ToolContext {
            workspace,
            cancel,
            undo: host.undo_log(),
            hidden: &self.hidden_paths,
        };
        // Refusals come first: a blocked call is never offered for approval.
        if let Err(error) = tool.precheck(&ctx, &arguments) {
            return (error.to_string(), true);
        }

        let capability = tool.capability();
        if mode.is_read_only() && capability != Capability::FsRead {
            return (
                format!(
                    "the `{}` capability is disabled while the chat is in {} mode",
                    capability.as_str(),
                    mode.as_str()
                ),
                true,
            );
        }
        let resource = arguments
            .get("path")
            .and_then(Value::as_str)
            .or_else(|| arguments.get("command").and_then(Value::as_str))
            .unwrap_or("");
        match self.policy.mode_for(capability, &call.name, resource) {
            Mode::Allow => {}
            Mode::Deny => {
                return (
                    format!(
                        "the `{}` capability is disabled by policy",
                        capability.as_str()
                    ),
                    true,
                );
            }
            Mode::Ask => {
                let request = PermissionRequest {
                    call_id: call.id.clone(),
                    tool: call.name.clone(),
                    capability,
                    summary: tool.describe(&arguments),
                    preview: tool.preview(&ctx, &arguments),
                };
                if !host.request_permission(&request, cancel) {
                    return ("permission was not granted".to_owned(), true);
                }
            }
        }
        if cancel.is_cancelled() {
            return ("cancelled before the tool started".to_owned(), true);
        }

        // `update_plan` is the one tool whose result is session state, not file output. The
        // runtime persists it through the host and emits the event after validation.
        if call.name == "update_plan" {
            let steps = match crate::tools::plan::parse_steps(&arguments) {
                Ok(steps) => steps,
                Err(error) => return (error.to_string(), true),
            };
            if let Err(error) = host.update_plan(steps.clone()) {
                return (error, true);
            }
            host.on_event(Event::PlanUpdated(steps.clone()));
            return (format!("plan updated ({} steps)", steps.len()), false);
        }

        if call.name == "exec_background" {
            let Some(command) = arguments.get("command").and_then(Value::as_str) else {
                return ("`command` must be a string".to_owned(), true);
            };
            let timeout = arguments
                .get("timeout_secs")
                .and_then(Value::as_u64)
                .unwrap_or(900)
                .clamp(1, 900);
            return match host.start_job(command, timeout) {
                Ok(id) => (format!("started {id}"), false),
                Err(error) => (error, true),
            };
        }

        if call.name == "job_output" {
            let Some(id) = arguments.get("id").and_then(Value::as_str) else {
                return ("`id` must be a string".to_owned(), true);
            };
            return match host.job_output(id) {
                Ok(Some((status, output))) => (format!("{status}\n{output}"), status == "failed"),
                Ok(None) => (format!("no job `{id}`"), true),
                Err(error) => (error, true),
            };
        }

        if call.name == "job_kill" {
            let Some(id) = arguments.get("id").and_then(Value::as_str) else {
                return ("`id` must be a string".to_owned(), true);
            };
            return match host.job_kill(id) {
                Ok(true) => (format!("stopping {id}"), false),
                Ok(false) => (format!("no job `{id}`"), true),
                Err(error) => (error, true),
            };
        }

        if call.name == "job_list" {
            return match host.job_list() {
                Ok(list) => (list, false),
                Err(error) => (error, true),
            };
        }

        if call.name == "diagnostics" {
            let Some(path) = arguments.get("path").and_then(Value::as_str) else {
                return ("`path` must be a string".to_owned(), true);
            };
            return match host.diagnostics(path) {
                Ok(Some(text)) => (text, false),
                Ok(None) => (
                    "no language server is configured for this file".to_owned(),
                    true,
                ),
                Err(error) => (error, true),
            };
        }

        if call.name == "task" {
            let description = arguments
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("research");
            let Some(prompt) = arguments
                .get("prompt")
                .and_then(Value::as_str)
                .filter(|prompt| !prompt.trim().is_empty())
            else {
                return ("`prompt` must not be empty".to_owned(), true);
            };
            return match host.spawn_agent(description, prompt) {
                Ok(summary) => (summary, false),
                Err(error) => (error, true),
            };
        }

        match tool.invoke(&ctx, &arguments) {
            Ok(output) => (output.content, output.is_error),
            Err(error) => (error.to_string(), true),
        }
    }
}

fn commit(session: &mut Session, host: &dyn Host, message: Message) -> Result<(), String> {
    host.on_message(&message)?;
    session.messages.push(message);
    Ok(())
}

/// Timing and token counts for one model response. Token counts come from the provider when
/// it reports them, and are estimated from text length otherwise.
fn model_stats(
    response: &CompletionResponse,
    sent_bytes: usize,
    first_output: Option<Duration>,
    total: Duration,
) -> ModelStats {
    let produced = response.content.len()
        + response.reasoning.len()
        + response
            .tool_calls
            .iter()
            .map(|c| c.name.len() + c.arguments.len())
            .sum::<usize>();
    let usage: Option<Usage> = response.usage;
    let (input_tokens, output_tokens) = match usage {
        Some(usage) => (usage.input_tokens, usage.output_tokens),
        None => (estimate_tokens(sent_bytes), estimate_tokens(produced)),
    };
    ModelStats {
        ttft_ms: first_output.map(millis),
        total_ms: millis(total),
        input_tokens,
        output_tokens,
        estimated: usage.is_none(),
    }
}

/// A rough token count from a byte count: about four bytes per token for English text.
pub fn estimate_tokens(bytes: usize) -> u64 {
    (bytes as u64).div_ceil(4)
}

fn millis(duration: Duration) -> u64 {
    duration.as_millis().min(u64::MAX as u128) as u64
}

/// Index of the first message to send. Keeps as many whole turns as fit in `budget`,
/// always keeps the current turn, and never starts mid-turn so tool results are not
/// orphaned from the calls that produced them.
/// The prefix of the message that carries a summary of earlier conversation.
pub const SUMMARY_PREFIX: &str = "Summary of the earlier conversation:\n";

const SUMMARY_INSTRUCTIONS: &str = "You summarise a conversation so that an assistant can carry \
on with it. Keep what was decided, the names of files and things involved, what the user asked \
for, and what is still open. Be concise and plain. Reply with the summary only.";

/// Compacting waits until the messages since the last summary fill this share of the budget.
const COMPACT_SHARE: (usize, usize) = (3, 4);
/// The fewest messages worth summarising.
const COMPACT_MIN_MESSAGES: usize = 4;
/// Bounds on one model response. A provider (or a compromised endpoint) must not be able to
/// make the runtime hold or execute an unbounded number of calls in one round trip.
const MAX_TOOL_CALLS: usize = 256;
const MAX_TOOL_NAME_BYTES: usize = 128;
const MAX_TOOL_ID_BYTES: usize = 256;
const MAX_TOOL_ARGUMENT_BYTES: usize = 4 * 1024 * 1024;
const MAX_TOTAL_TOOL_ARGUMENTS: usize = 16 * 1024 * 1024;

fn check_tool_calls(calls: &[ToolCall]) -> Result<(), String> {
    if calls.len() > MAX_TOOL_CALLS {
        return Err(format!(
            "the model requested {} tools in one response; the limit is {MAX_TOOL_CALLS}",
            calls.len()
        ));
    }
    let mut total = 0usize;
    for call in calls {
        if call.name.len() > MAX_TOOL_NAME_BYTES {
            return Err("a tool name in the response is too long".to_owned());
        }
        if call.id.len() > MAX_TOOL_ID_BYTES {
            return Err("a tool call id in the response is too long".to_owned());
        }
        if call.arguments.len() > MAX_TOOL_ARGUMENT_BYTES {
            return Err(format!(
                "the arguments for `{}` are too large",
                truncate_chars(&call.name, 64)
            ));
        }
        total = total.saturating_add(call.arguments.len());
    }
    if total > MAX_TOTAL_TOOL_ARGUMENTS {
        return Err("the model requested more tool arguments than one turn allows".to_owned());
    }
    Ok(())
}

/// The index of the newest message that is a summary, if there is one.
fn summary_index(messages: &[Message]) -> Option<usize> {
    messages.iter().rposition(
        |m| matches!(m, Message::System { content } if content.starts_with(SUMMARY_PREFIX)),
    )
}

fn summary_text(message: &Message) -> String {
    match message {
        Message::System { content } => content
            .strip_prefix(SUMMARY_PREFIX)
            .unwrap_or(content)
            .to_owned(),
        _ => String::new(),
    }
}

/// The system text for one request: the chat's own prompt, the skills index, and any summary of
/// earlier conversation. `None` when there is none of these.
pub(crate) fn system_text(
    base: Option<&str>,
    instructions: Option<&str>,
    skills: &str,
    summary: Option<&str>,
) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    if let Some(base) = base {
        parts.push(base.to_owned());
    }
    if let Some(instructions) = instructions {
        parts.push(instructions.to_owned());
    }
    if !skills.is_empty() {
        parts.push(skills.trim_end().to_owned());
    }
    if let Some(summary) = summary {
        parts.push(format!("Earlier in this conversation:\n{summary}"));
    }
    (!parts.is_empty()).then(|| parts.join("\n\n"))
}

/// The conversation as plain text for the summariser, newest parts kept if it is too long.
fn transcript(messages: &[Message], max_bytes: usize) -> String {
    let mut lines: Vec<String> = Vec::new();
    for message in messages {
        lines.push(match message {
            Message::System { content } => format!("Note: {content}"),
            Message::User {
                content,
                attachments,
            } => {
                let mut text = format!("User: {content}");
                for attachment in attachments {
                    text.push_str(&format!(
                        "\n  (attached {}: {})",
                        attachment.mime, attachment.name
                    ));
                }
                text
            }
            Message::Assistant {
                content,
                tool_calls,
                ..
            } => {
                let mut text = format!("Assistant: {content}");
                for call in tool_calls {
                    text.push_str(&format!(
                        "\n  (called {} with {})",
                        call.name, call.arguments
                    ));
                }
                text
            }
            Message::Tool {
                name,
                content,
                is_error,
                ..
            } => format!(
                "Tool {name} {}: {}",
                if *is_error { "failed" } else { "returned" },
                truncate_chars(content, 600)
            ),
        });
    }
    let mut kept: Vec<&String> = Vec::new();
    let mut total = 0;
    for line in lines.iter().rev() {
        total += line.len();
        if total > max_bytes {
            break;
        }
        kept.push(line);
    }
    kept.reverse();
    kept.into_iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) fn context_start(messages: &[Message], budget: usize) -> usize {
    let Some(last_user) = messages
        .iter()
        .rposition(|m| matches!(m, Message::User { .. }))
    else {
        return 0;
    };

    let mut total: usize = messages[last_user..]
        .iter()
        .map(Message::approx_bytes)
        .sum();
    let mut start = last_user;
    for index in (0..last_user).rev() {
        total += messages[index].approx_bytes();
        if total > budget {
            break;
        }
        if matches!(messages[index], Message::User { .. }) {
            start = index;
        }
    }
    start
}

/// Caps a tool result at `max` bytes on a character boundary, noting what was dropped.
pub(crate) fn truncate_output(mut text: String, max: usize) -> String {
    if text.len() <= max {
        return text;
    }
    let mut cut = max;
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    let omitted = text.len() - cut;
    text.truncate(cut);
    text.push_str(&format!("\n[output truncated: {omitted} bytes omitted]"));
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::Usage;
    use crate::permission::Capability;
    use crate::provider::{CompletionResponse, StopReason};
    use crate::session::SessionMeta;
    use crate::tool::{Tool, ToolError, ToolOutput};
    use std::collections::VecDeque;
    use std::sync::Arc;
    use std::sync::Mutex;

    /// Replays scripted responses and records what it was asked.
    struct ScriptedProvider {
        script: Mutex<VecDeque<Result<CompletionResponse, ProviderError>>>,
        seen_message_counts: Mutex<Vec<usize>>,
    }

    impl ScriptedProvider {
        fn new(script: Vec<Result<CompletionResponse, ProviderError>>) -> Self {
            Self {
                script: Mutex::new(script.into()),
                seen_message_counts: Mutex::new(Vec::new()),
            }
        }
    }

    impl Provider for ScriptedProvider {
        fn id(&self) -> &str {
            "scripted"
        }

        fn complete(
            &self,
            request: &CompletionRequest<'_>,
            on_delta: &mut dyn FnMut(Delta<'_>),
            _cancel: &CancelToken,
        ) -> Result<CompletionResponse, ProviderError> {
            self.seen_message_counts
                .lock()
                .unwrap()
                .push(request.messages.len());
            let next = self
                .script
                .lock()
                .unwrap()
                .pop_front()
                .expect("script exhausted");
            if let Ok(response) = &next {
                if !response.reasoning.is_empty() {
                    on_delta(Delta::Reasoning(&response.reasoning));
                }
                if !response.content.is_empty() {
                    on_delta(Delta::Text(&response.content));
                }
            }
            next
        }
    }

    fn text(content: &str) -> CompletionResponse {
        CompletionResponse {
            content: content.to_owned(),
            reasoning: String::new(),
            tool_calls: Vec::new(),
            usage: Some(Usage {
                input_tokens: 3,
                output_tokens: 4,
            }),
            stop: StopReason::EndTurn,
        }
    }

    fn calls(calls: Vec<ToolCall>) -> CompletionResponse {
        CompletionResponse {
            content: String::new(),
            reasoning: String::new(),
            tool_calls: calls,
            usage: None,
            stop: StopReason::ToolUse,
        }
    }

    fn call(id: &str, name: &str, arguments: &str) -> ToolCall {
        ToolCall {
            id: id.to_owned(),
            name: name.to_owned(),
            arguments: arguments.to_owned(),
        }
    }

    #[derive(Default)]
    struct RecordingHost {
        events: Mutex<Vec<Event>>,
        messages: Mutex<Vec<Message>>,
        permission_answer: bool,
        permission_requests: Mutex<Vec<PermissionRequest>>,
        fail_after_messages: Option<usize>,
    }

    impl Host for RecordingHost {
        fn on_event(&self, event: Event) {
            self.events.lock().unwrap().push(event);
        }

        fn on_message(&self, message: &Message) -> Result<(), String> {
            let mut messages = self.messages.lock().unwrap();
            if let Some(limit) = self.fail_after_messages {
                if messages.len() >= limit {
                    return Err("disk full".into());
                }
            }
            messages.push(message.clone());
            Ok(())
        }

        fn request_permission(&self, request: &PermissionRequest, cancel: &CancelToken) -> bool {
            self.permission_requests
                .lock()
                .unwrap()
                .push(request.clone());
            self.permission_answer && !cancel.is_cancelled()
        }
    }

    /// A tool that records how often it ran.
    struct CountingTool {
        runs: Arc<Mutex<u32>>,
        capability: Capability,
        refuse: bool,
    }

    impl Tool for CountingTool {
        fn name(&self) -> &str {
            "count"
        }
        fn description(&self) -> &str {
            "counts"
        }
        fn parameters(&self) -> Value {
            serde_json::json!({"type": "object"})
        }
        fn capability(&self) -> Capability {
            self.capability
        }
        fn precheck(&self, _ctx: &ToolContext<'_>, _args: &Value) -> Result<(), ToolError> {
            if self.refuse {
                Err(ToolError::Blocked("never allowed".into()))
            } else {
                Ok(())
            }
        }
        fn invoke(&self, _ctx: &ToolContext<'_>, _args: &Value) -> Result<ToolOutput, ToolError> {
            *self.runs.lock().unwrap() += 1;
            Ok(ToolOutput::ok("counted"))
        }
    }

    fn session() -> Session {
        Session::new(SessionMeta {
            id: "t".into(),
            title: None,
            provider: "scripted".into(),
            model: "m".into(),
            created_ms: 0,
            workspace: std::env::temp_dir(),
            system_prompt: Some("be brief".into()),
            mode: crate::session::AgentMode::Build,
            plan: Vec::new(),
            parent_id: None,
            checkpoints: Vec::new(),
            cost_micros: 0,
        })
    }

    fn runtime_with_counter(mode: Mode, refuse: bool) -> (Runtime, Arc<Mutex<u32>>) {
        let runs = Arc::new(Mutex::new(0));
        let mut tools = ToolRegistry::new();
        tools.register(Arc::new(CountingTool {
            runs: runs.clone(),
            capability: Capability::Exec,
            refuse,
        }));
        let policy = PermissionPolicy::new(Mode::Allow, Mode::Ask, mode);
        (Runtime::new(tools, policy, Limits::default()), runs)
    }

    #[test]
    fn plain_answer_completes_and_records_history() {
        let (runtime, _) = runtime_with_counter(Mode::Allow, false);
        let provider = ScriptedProvider::new(vec![Ok(text("hello"))]);
        let host = RecordingHost::default();
        let mut session = session();

        let outcome = runtime.run_turn(
            &mut session,
            "hi",
            &provider,
            "m",
            &host,
            &CancelToken::new(),
        );

        assert_eq!(outcome, TurnOutcome::Completed);
        assert_eq!(session.messages.len(), 2);
        let events = host.events.lock().unwrap();
        assert!(
            events
                .iter()
                .any(|e| matches!(e, Event::TextDelta(t) if t == "hello"))
        );
        assert!(events.iter().any(|e| matches!(e, Event::ModelCall(s) if s.input_tokens == 3 && s.output_tokens == 4 && !s.estimated)));
    }

    #[test]
    fn reasoning_is_streamed_and_kept_in_history_but_not_sent_back() {
        let (runtime, _) = runtime_with_counter(Mode::Allow, false);
        let mut response = text("answer");
        response.reasoning = "let me think".into();
        let provider = ScriptedProvider::new(vec![Ok(response)]);
        let host = RecordingHost::default();
        let mut session = session();

        runtime.run_turn(
            &mut session,
            "q",
            &provider,
            "m",
            &host,
            &CancelToken::new(),
        );

        assert!(
            host.events
                .lock()
                .unwrap()
                .iter()
                .any(|e| matches!(e, Event::ReasoningDelta(r) if r == "let me think"))
        );
        assert!(matches!(
            &session.messages[1],
            Message::Assistant { reasoning, .. } if reasoning == "let me think"
        ));
    }

    #[test]
    fn missing_usage_is_estimated_and_marked_so() {
        let (runtime, _) = runtime_with_counter(Mode::Allow, false);
        let mut response = text("abcdefgh");
        response.usage = None;
        let provider = ScriptedProvider::new(vec![Ok(response)]);
        let host = RecordingHost::default();
        let mut session = session();

        runtime.run_turn(
            &mut session,
            "hello there",
            &provider,
            "m",
            &host,
            &CancelToken::new(),
        );

        let stats = host
            .events
            .lock()
            .unwrap()
            .iter()
            .find_map(|e| match e {
                Event::ModelCall(stats) => Some(*stats),
                _ => None,
            })
            .expect("a model call was reported");
        assert!(stats.estimated);
        assert_eq!(stats.output_tokens, 2, "8 bytes is about 2 tokens");
        assert!(stats.input_tokens > 0);
    }

    #[test]
    fn tool_calls_are_executed_and_answered() {
        let (runtime, runs) = runtime_with_counter(Mode::Allow, false);
        let provider = ScriptedProvider::new(vec![
            Ok(calls(vec![call("c1", "count", "{}")])),
            Ok(text("done")),
        ]);
        let host = RecordingHost::default();
        let mut session = session();

        let outcome = runtime.run_turn(
            &mut session,
            "go",
            &provider,
            "m",
            &host,
            &CancelToken::new(),
        );

        assert_eq!(outcome, TurnOutcome::Completed);
        assert_eq!(*runs.lock().unwrap(), 1);
        assert!(matches!(
            &session.messages[2],
            Message::Tool { call_id, content, is_error: false, .. }
                if call_id == "c1" && content == "counted"
        ));
        assert!(matches!(session.messages[3], Message::Assistant { .. }));
    }

    #[test]
    fn refused_calls_never_ask_for_permission() {
        let (runtime, runs) = runtime_with_counter(Mode::Ask, true);
        let provider = ScriptedProvider::new(vec![
            Ok(calls(vec![call("c1", "count", "{}")])),
            Ok(text("ok")),
        ]);
        let host = RecordingHost {
            permission_answer: true,
            ..Default::default()
        };
        let mut session = session();

        runtime.run_turn(
            &mut session,
            "go",
            &provider,
            "m",
            &host,
            &CancelToken::new(),
        );

        assert_eq!(*runs.lock().unwrap(), 0);
        assert!(
            host.permission_requests.lock().unwrap().is_empty(),
            "a blocked call is not offered"
        );
        assert!(matches!(
            &session.messages[2],
            Message::Tool { content, is_error: true, .. } if content == "blocked: never allowed"
        ));
    }

    #[test]
    fn ask_mode_denies_when_host_refuses() {
        let (runtime, runs) = runtime_with_counter(Mode::Ask, false);
        let provider = ScriptedProvider::new(vec![
            Ok(calls(vec![call("c1", "count", "{}")])),
            Ok(text("ok")),
        ]);
        let host = RecordingHost::default();
        let mut session = session();

        runtime.run_turn(
            &mut session,
            "go",
            &provider,
            "m",
            &host,
            &CancelToken::new(),
        );

        assert_eq!(
            *runs.lock().unwrap(),
            0,
            "tool must not run without permission"
        );
        assert!(matches!(
            &session.messages[2],
            Message::Tool { content, is_error: true, .. } if content == "permission was not granted"
        ));
        assert_eq!(host.permission_requests.lock().unwrap().len(), 1);
    }

    #[test]
    fn ask_mode_runs_when_host_allows() {
        let (runtime, runs) = runtime_with_counter(Mode::Ask, false);
        let provider = ScriptedProvider::new(vec![
            Ok(calls(vec![call("c1", "count", "{}")])),
            Ok(text("ok")),
        ]);
        let host = RecordingHost {
            permission_answer: true,
            ..Default::default()
        };
        let mut session = session();

        runtime.run_turn(
            &mut session,
            "go",
            &provider,
            "m",
            &host,
            &CancelToken::new(),
        );
        assert_eq!(*runs.lock().unwrap(), 1);
    }

    #[test]
    fn deny_mode_never_invokes_the_tool() {
        let (runtime, runs) = runtime_with_counter(Mode::Deny, false);
        let provider = ScriptedProvider::new(vec![
            Ok(calls(vec![call("c1", "count", "{}")])),
            Ok(text("ok")),
        ]);
        let host = RecordingHost {
            permission_answer: true,
            ..Default::default()
        };
        let mut session = session();

        runtime.run_turn(
            &mut session,
            "go",
            &provider,
            "m",
            &host,
            &CancelToken::new(),
        );
        assert_eq!(*runs.lock().unwrap(), 0);
        assert!(host.permission_requests.lock().unwrap().is_empty());
    }

    #[test]
    fn bad_calls_become_error_results_and_the_loop_continues() {
        let (runtime, _) = runtime_with_counter(Mode::Allow, false);
        let provider = ScriptedProvider::new(vec![
            Ok(calls(vec![
                call("a", "no_such_tool", "{}"),
                call("b", "count", "{not json"),
                call("c", "count", "[1,2]"),
            ])),
            Ok(text("recovered")),
        ]);
        let host = RecordingHost::default();
        let mut session = session();

        let outcome = runtime.run_turn(
            &mut session,
            "go",
            &provider,
            "m",
            &host,
            &CancelToken::new(),
        );
        assert_eq!(outcome, TurnOutcome::Completed);
        let errors: Vec<&str> = session
            .messages
            .iter()
            .filter_map(|m| match m {
                Message::Tool {
                    content,
                    is_error: true,
                    ..
                } => Some(content.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(errors.len(), 3);
        assert!(errors[0].contains("unknown tool"));
        assert!(errors[1].contains("not valid JSON"));
        assert!(errors[2].contains("JSON object"));
    }

    #[test]
    fn cancellation_before_start_skips_the_provider() {
        let (runtime, _) = runtime_with_counter(Mode::Allow, false);
        let provider = ScriptedProvider::new(vec![]);
        let host = RecordingHost::default();
        let mut session = session();
        let cancel = CancelToken::new();
        cancel.cancel();

        let outcome = runtime.run_turn(&mut session, "hi", &provider, "m", &host, &cancel);
        assert_eq!(outcome, TurnOutcome::Cancelled);
        assert!(provider.seen_message_counts.lock().unwrap().is_empty());
    }

    #[test]
    fn cancelled_turn_still_answers_pending_tool_calls() {
        let (runtime, runs) = runtime_with_counter(Mode::Allow, false);
        let cancel = CancelToken::new();
        // The provider cancels mid-response after asking for two calls; neither runs.
        struct CancellingProvider(CancelToken);
        impl Provider for CancellingProvider {
            fn id(&self) -> &str {
                "cancelling"
            }
            fn complete(
                &self,
                _request: &CompletionRequest<'_>,
                _on_delta: &mut dyn FnMut(Delta<'_>),
                _cancel: &CancelToken,
            ) -> Result<CompletionResponse, ProviderError> {
                self.0.cancel();
                Ok(calls(vec![
                    call("x", "count", "{}"),
                    call("y", "count", "{}"),
                ]))
            }
        }
        let provider = CancellingProvider(cancel.clone());
        let host = RecordingHost::default();
        let mut session = session();

        let outcome = runtime.run_turn(&mut session, "go", &provider, "m", &host, &cancel);
        assert_eq!(outcome, TurnOutcome::Cancelled);
        assert_eq!(*runs.lock().unwrap(), 0);
        let answered: Vec<&String> = session
            .messages
            .iter()
            .filter_map(|m| match m {
                Message::Tool { call_id, .. } => Some(call_id),
                _ => None,
            })
            .collect();
        assert_eq!(answered.len(), 2, "every tool call needs an answer");
    }

    #[test]
    fn iteration_limit_stops_runaway_tool_loops() {
        let runtime = Runtime::new(
            ToolRegistry::new(),
            PermissionPolicy::default(),
            Limits {
                max_iterations: 3,
                ..Limits::default()
            },
        );
        let script = (0..3)
            .map(|i| Ok(calls(vec![call(&format!("c{i}"), "missing", "{}")])))
            .collect();
        let provider = ScriptedProvider::new(script);
        let host = RecordingHost::default();
        let mut session = session();

        let outcome = runtime.run_turn(
            &mut session,
            "go",
            &provider,
            "m",
            &host,
            &CancelToken::new(),
        );
        assert_eq!(outcome, TurnOutcome::MaxIterations);
    }

    #[test]
    fn persistence_failure_aborts_the_turn() {
        let (runtime, _) = runtime_with_counter(Mode::Allow, false);
        let provider = ScriptedProvider::new(vec![Ok(text("hello"))]);
        let host = RecordingHost {
            fail_after_messages: Some(1),
            ..Default::default()
        };
        let mut session = session();

        let outcome = runtime.run_turn(
            &mut session,
            "hi",
            &provider,
            "m",
            &host,
            &CancelToken::new(),
        );
        assert_eq!(outcome, TurnOutcome::Failed("disk full".into()));
        assert_eq!(
            session.messages.len(),
            1,
            "memory must not run ahead of storage"
        );
    }

    #[test]
    fn provider_failure_is_reported() {
        let (runtime, _) = runtime_with_counter(Mode::Allow, false);
        let provider = ScriptedProvider::new(vec![Err(ProviderError::Http {
            status: 401,
            body: "bad key".into(),
        })]);
        let host = RecordingHost::default();
        let mut session = session();

        let outcome = runtime.run_turn(
            &mut session,
            "hi",
            &provider,
            "m",
            &host,
            &CancelToken::new(),
        );
        assert!(matches!(outcome, TurnOutcome::Failed(msg) if msg.contains("401")));
    }

    #[test]
    fn an_unbounded_tool_response_fails_before_it_is_committed() {
        let (runtime, _) = runtime_with_counter(Mode::Allow, false);
        let script = (0..=MAX_TOOL_CALLS)
            .map(|index| call(&format!("c{index}"), "count", "{}"))
            .collect();
        let provider = ScriptedProvider::new(vec![Ok(calls(script))]);
        let host = RecordingHost::default();
        let mut session = session();

        let outcome = runtime.run_turn(
            &mut session,
            "go",
            &provider,
            "m",
            &host,
            &CancelToken::new(),
        );
        assert!(matches!(outcome, TurnOutcome::Failed(message) if message.contains("limit")));
        assert_eq!(
            session.messages.len(),
            1,
            "only the user message is kept when the response is rejected"
        );
    }

    #[test]
    fn context_window_keeps_whole_turns_within_budget() {
        let msg = |s: &str| Message::User {
            content: s.into(),
            attachments: Vec::new(),
        };
        let messages = vec![
            msg(&"a".repeat(100)),
            Message::Assistant {
                content: "b".repeat(100),
                reasoning: String::new(),
                tool_calls: vec![],
                stats: None,
            },
            msg("c"),
            Message::Assistant {
                content: "d".into(),
                reasoning: String::new(),
                tool_calls: vec![],
                stats: None,
            },
            msg("e"),
        ];
        // Budget covers only the current user message.
        assert_eq!(context_start(&messages, 1), 4);
        // Budget covers the second turn but not the first: start at its user message.
        assert_eq!(context_start(&messages, 10), 2);
        // The 100-byte assistant reply in the first turn fits in 150 bytes, but a turn
        // is never started mid-way, so the window still begins at a user message.
        assert_eq!(context_start(&messages, 150), 2);
        // Budget fits everything.
        assert_eq!(context_start(&messages, 10_000), 0);
    }

    #[test]
    fn output_truncation_respects_char_boundaries() {
        let text = "héllo wörld".repeat(10);
        let cut = truncate_output(text.clone(), 7);
        assert!(cut.starts_with("héllo"));
        assert!(cut.contains("truncated"));
        assert_eq!(truncate_output("short".into(), 100), "short");
    }

    #[test]
    fn token_estimates_round_up() {
        assert_eq!(estimate_tokens(0), 0);
        assert_eq!(estimate_tokens(1), 1);
        assert_eq!(estimate_tokens(8), 2);
    }

    /// Records the system text and the number of messages of every request.
    struct SystemRecorder {
        systems: Mutex<Vec<Option<String>>>,
        counts: Mutex<Vec<usize>>,
        replies: Mutex<VecDeque<String>>,
    }

    impl Provider for SystemRecorder {
        fn id(&self) -> &str {
            "recorder"
        }

        fn complete(
            &self,
            request: &CompletionRequest<'_>,
            _on_delta: &mut dyn FnMut(Delta<'_>),
            _cancel: &CancelToken,
        ) -> Result<CompletionResponse, ProviderError> {
            self.systems
                .lock()
                .unwrap()
                .push(request.system.map(str::to_owned));
            self.counts.lock().unwrap().push(request.messages.len());
            let reply = self.replies.lock().unwrap().pop_front().unwrap_or_default();
            Ok(text(&reply))
        }
    }

    #[test]
    fn a_long_conversation_is_summarised_and_the_summary_travels_in_the_system_text() {
        let mut tools = ToolRegistry::new();
        tools.register(Arc::new(CountingTool {
            runs: Arc::new(Mutex::new(0)),
            capability: Capability::Exec,
            refuse: false,
        }));
        let limits = Limits {
            context_budget_bytes: 4000,
            ..Limits::default()
        };
        let runtime = Runtime::new(
            tools,
            PermissionPolicy::new(Mode::Allow, Mode::Allow, Mode::Allow),
            limits,
        );
        let provider = SystemRecorder {
            systems: Mutex::new(Vec::new()),
            counts: Mutex::new(Vec::new()),
            replies: Mutex::new(VecDeque::from(vec![
                "the summary".to_owned(),
                "answer".to_owned(),
            ])),
        };
        let mut session = session();
        for i in 0..6 {
            session.messages.push(Message::User {
                content: format!("q{i} {}", "x".repeat(1000)),
                attachments: Vec::new(),
            });
            session.messages.push(Message::Assistant {
                content: format!("a{i} {}", "y".repeat(1000)),
                reasoning: String::new(),
                tool_calls: Vec::new(),
                stats: None,
            });
        }
        let host = RecordingHost::default();

        let outcome = runtime.run_turn(
            &mut session,
            "next",
            &provider,
            "m",
            &host,
            &CancelToken::new(),
        );

        assert_eq!(outcome, TurnOutcome::Completed);
        let recorded = host.messages.lock().unwrap();
        assert!(
            recorded.iter().any(|m| matches!(m, Message::System { content } if content == "Summary of the earlier conversation:\nthe summary")),
            "the summary is kept in history"
        );
        let systems = provider.systems.lock().unwrap();
        let answer_system = systems.last().unwrap().as_deref().unwrap();
        assert!(
            answer_system.contains("Earlier in this conversation:\nthe summary"),
            "{answer_system}"
        );
        let counts = provider.counts.lock().unwrap();
        assert_eq!(
            counts[counts.len() - 1],
            1,
            "only the new message is sent with the summary"
        );
    }

    #[test]
    fn the_skills_index_is_part_of_the_system_text() {
        let folder =
            std::env::temp_dir().join(format!("typic-runtime-skills-{}", std::process::id()));
        let skill = folder.join("release");
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(
            skill.join("SKILL.md"),
            "---\nname: release\ndescription: cut a release\n---\nbody",
        )
        .unwrap();
        let runtime = Runtime::new(
            ToolRegistry::new(),
            PermissionPolicy::new(Mode::Allow, Mode::Allow, Mode::Allow),
            Limits::default(),
        )
        .with_skill_folders(vec![folder.clone()]);
        let provider = SystemRecorder {
            systems: Mutex::new(Vec::new()),
            counts: Mutex::new(Vec::new()),
            replies: Mutex::new(VecDeque::from(vec!["ok".to_owned()])),
        };
        let mut session = session();
        runtime.run_turn(
            &mut session,
            "hi",
            &provider,
            "m",
            &RecordingHost::default(),
            &CancelToken::new(),
        );
        let _ = std::fs::remove_dir_all(&folder);
        let systems = provider.systems.lock().unwrap();
        let system = systems[0].as_deref().unwrap();
        assert!(system.contains("- release: cut a release"), "{system}");
        assert!(
            system.starts_with("be brief"),
            "the chat's own prompt comes first: {system}"
        );
    }
}
