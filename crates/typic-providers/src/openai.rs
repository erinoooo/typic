//! Provider for OpenAI-compatible chat-completions endpoints.
//!
//! Sends `POST {base_url}/chat/completions` with `stream: true` and parses the
//! server-sent-event response incrementally, so text reaches the user as it is generated.
//! Tool calls arrive as fragments keyed by index and are reassembled here.
//!
//! Reasoning is reported separately from the answer. It arrives in `reasoning_content` or
//! `reasoning` fields, or inline between `<think>` and `</think>` tags, which several local
//! reasoning models use. Tags split across streamed chunks are handled.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use typic_core::{
    CancelToken, CompletionRequest, CompletionResponse, Delta, Message, Provider, ProviderError,
    StopReason, ToolCall, Usage,
};

const THINK_OPEN: &str = "<think>";
const THINK_CLOSE: &str = "</think>";
/// How much of an HTTP error body is kept for the user. A broken or hostile endpoint must not
/// be able to make the service hold an arbitrarily large response in memory.
pub(crate) const MAX_ERROR_BODY: u64 = 64 * 1024;
/// One streamed event line. A provider that sends an unbounded line must not exhaust memory.
pub(crate) const MAX_STREAM_LINE: usize = 128 * 1024;
/// Total answer and reasoning text kept from one response.
pub(crate) const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
/// A non-streamed reply is read as one document; this bounds a broken server's response.
const MAX_WHOLE_DOCUMENT: usize = 8 * 1024 * 1024;

/// Connection settings for one endpoint. Credentials are supplied by the caller, who reads
/// them from a key file or the environment; they are never part of the settings file itself.
#[derive(Debug, Clone)]
pub struct OpenAiConfig {
    pub id: String,
    pub base_url: String,
    pub api_key: Option<String>,
    /// Extra request headers, for a provider that needs more than a bearer token.
    pub headers: std::collections::BTreeMap<String, String>,
    pub connect_timeout: Duration,
    /// Upper bound on a whole request, including streaming.
    pub request_timeout: Duration,
    /// Retries for failures that happen before any output was produced.
    pub max_retries: u32,
}

pub struct OpenAiCompatible {
    config: OpenAiConfig,
    agent: ureq::Agent,
}

impl OpenAiCompatible {
    pub fn new(config: OpenAiConfig) -> Self {
        let agent = ureq::Agent::config_builder()
            .timeout_connect(Some(config.connect_timeout))
            .timeout_global(Some(config.request_timeout))
            // Let us read error bodies and map status codes ourselves.
            .http_status_as_error(false)
            .build()
            .into();
        Self { config, agent }
    }

    fn endpoint(&self) -> String {
        format!(
            "{}/chat/completions",
            self.config.base_url.trim_end_matches('/')
        )
    }

    fn attempt(
        &self,
        body: &[u8],
        session_id: &str,
        on_delta: &mut dyn FnMut(Delta<'_>),
        cancel: &CancelToken,
    ) -> Result<CompletionResponse, ProviderError> {
        if cancel.is_cancelled() {
            return Err(ProviderError::Cancelled);
        }
        let mut request = self
            .agent
            .post(&self.endpoint())
            .header("Content-Type", "application/json")
            .header("Accept", "text/event-stream")
            .header("User-Agent", concat!("typic/", env!("CARGO_PKG_VERSION")));
        for (name, value) in &self.config.headers {
            request = request.header(name.as_str(), value.as_str());
        }
        // OpenCode Go routes and caches by conversation. Its API asks coding clients to send
        // this header; without it a normal OpenAI-compatible request is rejected with 400.
        if self
            .config
            .base_url
            .to_ascii_lowercase()
            .contains("opencode.ai/")
        {
            request = request.header("x-opencode-session", session_id);
        }
        if let Some(key) = &self.config.api_key {
            request = request.header("Authorization", format!("Bearer {key}"));
        }

        let mut response = request.send(body).map_err(transport)?;
        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            let text = response
                .body_mut()
                .with_config()
                .limit(MAX_ERROR_BODY)
                .read_to_string()
                .unwrap_or_default();
            return Err(ProviderError::Http {
                status,
                body: truncate(&text, 2000),
            });
        }
        let reader = BufReader::new(response.into_body().into_reader());
        parse_stream(reader, on_delta, cancel)
    }
}

impl Provider for OpenAiCompatible {
    fn id(&self) -> &str {
        &self.config.id
    }

    fn complete(
        &self,
        request: &CompletionRequest<'_>,
        on_delta: &mut dyn FnMut(Delta<'_>),
        cancel: &CancelToken,
    ) -> Result<CompletionResponse, ProviderError> {
        let body = serde_json::to_vec(&build_body(request))
            .map_err(|e| ProviderError::Other(format!("cannot encode request: {e}")))?;

        let mut attempt = 0;
        loop {
            // Once anything has reached the user, a retry would repeat it, so only failures
            // that happen before the first output are retried.
            let mut emitted = false;
            let result = {
                let mut forward = |delta: Delta<'_>| {
                    emitted = true;
                    on_delta(delta);
                };
                self.attempt(&body, request.session_id, &mut forward, cancel)
            };
            match result {
                Ok(response) => return Ok(response),
                Err(error)
                    if error.is_retryable()
                        && !emitted
                        && attempt < self.config.max_retries
                        && !cancel.is_cancelled() =>
                {
                    attempt += 1;
                    if !sleep_unless_cancelled(backoff(attempt), cancel) {
                        return Err(ProviderError::Cancelled);
                    }
                }
                Err(error) => return Err(error),
            }
        }
    }
}

pub(crate) fn transport(error: ureq::Error) -> ProviderError {
    ProviderError::Transport(error.to_string())
}

pub(crate) fn backoff(attempt: u32) -> Duration {
    Duration::from_millis(500u64 << (attempt.saturating_sub(1)).min(4))
}

/// Sleeps in small steps so cancellation is noticed promptly. Returns `false` if cancelled.
pub(crate) fn sleep_unless_cancelled(duration: Duration, cancel: &CancelToken) -> bool {
    let deadline = Instant::now() + duration;
    loop {
        if cancel.is_cancelled() {
            return false;
        }
        let now = Instant::now();
        if now >= deadline {
            return true;
        }
        thread::sleep((deadline - now).min(Duration::from_millis(50)));
    }
}

pub(crate) fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_owned()
    } else {
        text.chars().take(max).collect::<String>() + "…"
    }
}

/// A user message with optional images or files encoded as content parts.
fn user_message(content: &str, attachments: &[typic_core::Attachment]) -> Value {
    if attachments.is_empty() {
        return json!({"role": "user", "content": content});
    }
    let mut parts = vec![json!({"type": "text", "text": content})];
    for attachment in attachments {
        if attachment.mime.starts_with("image/") {
            parts.push(json!({
                "type": "image_url",
                "image_url": {
                    "url": format!("data:{};base64,{}", attachment.mime, attachment.data)
                }
            }));
        } else if attachment.mime == "application/pdf" {
            parts.push(json!({
                "type": "file",
                "file": {
                    "filename": attachment.name,
                    "file_data": format!("data:application/pdf;base64,{}", attachment.data)
                }
            }));
        } else {
            parts.push(json!({
                "type": "text",
                "text": format!("[attached file {} ({})]", attachment.name, attachment.mime)
            }));
        }
    }
    json!({"role": "user", "content": parts})
}

/// Builds the chat-completions request body. Reasoning from earlier turns is not sent back.
pub(crate) fn build_body(request: &CompletionRequest<'_>) -> Value {
    let mut messages = Vec::with_capacity(request.messages.len() + 1);
    if let Some(system) = request.system {
        messages.push(json!({"role": "system", "content": system}));
    }
    for message in request.messages {
        messages.push(match message {
            Message::System { content } => json!({"role": "system", "content": content}),
            Message::User {
                content,
                attachments,
            } => user_message(content, attachments),
            Message::Assistant {
                content,
                tool_calls,
                ..
            } => {
                let mut value = json!({"role": "assistant", "content": content});
                if !tool_calls.is_empty() {
                    value["tool_calls"] = tool_calls
                        .iter()
                        .map(|call| {
                            json!({
                                "id": call.id,
                                "type": "function",
                                "function": {"name": call.name, "arguments": call.arguments}
                            })
                        })
                        .collect();
                }
                value
            }
            Message::Tool {
                call_id, content, ..
            } => json!({"role": "tool", "tool_call_id": call_id, "content": content}),
        });
    }

    let mut body = json!({
        "model": request.model,
        "messages": messages,
        "stream": true,
        "stream_options": {"include_usage": true},
    });
    if !request.tools.is_empty() {
        body["tools"] = request
            .tools
            .iter()
            .map(|tool| {
                json!({
                    "type": "function",
                    "function": {
                        "name": tool.name,
                        "description": tool.description,
                        "parameters": tool.parameters,
                    }
                })
            })
            .collect();
    }
    body
}

/// Reads a server-sent-event stream, or a single JSON document if the server ignored
/// `stream: true`.
pub(crate) fn parse_stream<R: BufRead>(
    mut reader: R,
    on_delta: &mut dyn FnMut(Delta<'_>),
    cancel: &CancelToken,
) -> Result<CompletionResponse, ProviderError> {
    let mut acc = Accumulator::default();
    let mut saw_event = false;
    let mut saw_done = false;
    let mut buffer = Vec::new();

    loop {
        if cancel.is_cancelled() {
            return Err(ProviderError::Cancelled);
        }
        buffer.clear();
        let read = reader
            .by_ref()
            .take((MAX_STREAM_LINE + 1) as u64)
            .read_until(b'\n', &mut buffer)
            .map_err(transport_io)?;
        if read == 0 {
            break;
        }
        if buffer.len() > MAX_STREAM_LINE {
            return Err(ProviderError::Malformed(
                "a streamed event line is too long".into(),
            ));
        }
        let line = std::str::from_utf8(&buffer)
            .map_err(|e| ProviderError::Malformed(format!("bad stream text: {e}")))?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        if let Some(data) = trimmed.strip_prefix("data:") {
            saw_event = true;
            let data = data.trim_start();
            if data == "[DONE]" {
                saw_done = true;
                break;
            }
            let chunk: Value = serde_json::from_str(data)
                .map_err(|e| ProviderError::Malformed(format!("bad stream chunk: {e}")))?;
            acc.apply_chunk(&chunk, on_delta)?;
        } else if !saw_event && trimmed.starts_with('{') {
            let mut whole = trimmed.to_owned();
            loop {
                buffer.clear();
                let read = reader
                    .by_ref()
                    .take((MAX_STREAM_LINE + 1) as u64)
                    .read_until(b'\n', &mut buffer)
                    .map_err(transport_io)?;
                if read == 0 {
                    break;
                }
                if whole.len() + buffer.len() > MAX_WHOLE_DOCUMENT {
                    return Err(ProviderError::Malformed(
                        "the non-streamed response is too large".into(),
                    ));
                }
                whole.push('\n');
                whole
                    .push_str(std::str::from_utf8(&buffer).map_err(|e| {
                        ProviderError::Malformed(format!("bad response text: {e}"))
                    })?);
            }
            return parse_whole_document(&whole, on_delta);
        }
        // Other SSE fields (`event:`, `id:`, comments) carry nothing we use.
    }
    if !saw_done && !acc.completed() {
        return Err(ProviderError::Transport(
            "the stream ended before the response was complete".into(),
        ));
    }
    if !saw_event && acc.is_empty() {
        return Err(ProviderError::Transport(
            "the provider returned an empty response".into(),
        ));
    }
    acc.flush(on_delta);
    acc.finish()
}

fn parse_whole_document(
    text: &str,
    on_delta: &mut dyn FnMut(Delta<'_>),
) -> Result<CompletionResponse, ProviderError> {
    let mut document: Value = serde_json::from_str(text)
        .map_err(|e| ProviderError::Malformed(format!("unreadable response: {e}")))?;
    // A non-streamed reply carries `message`; reuse the streamed path by treating it as one delta.
    if let Some(choice) = document["choices"].get_mut(0) {
        let message = choice.get("message").cloned().unwrap_or(Value::Null);
        choice["delta"] = message;
    }
    let mut acc = Accumulator::default();
    acc.apply_chunk(&document, on_delta)?;
    acc.flush(on_delta);
    acc.finish()
}

pub(crate) fn transport_io(error: std::io::Error) -> ProviderError {
    ProviderError::Transport(error.to_string())
}

#[derive(Default)]
struct PartialCall {
    id: String,
    name: String,
    arguments: String,
}

/// Folds streamed chunks into one response, splitting reasoning from the answer.
#[derive(Default)]
struct Accumulator {
    content: String,
    reasoning: String,
    calls: BTreeMap<usize, PartialCall>,
    usage: Option<Usage>,
    finish: Option<String>,
    /// Inside an inline `<think>` block.
    in_think: bool,
    /// Text that may be the start of a tag, held until the next chunk shows whether it is one.
    pending: String,
}

impl Accumulator {
    fn completed(&self) -> bool {
        self.finish.is_some()
    }

    fn is_empty(&self) -> bool {
        self.content.is_empty() && self.reasoning.is_empty() && self.calls.is_empty()
    }

    fn apply_chunk(
        &mut self,
        chunk: &Value,
        on_delta: &mut dyn FnMut(Delta<'_>),
    ) -> Result<(), ProviderError> {
        if let Some(error) = chunk.get("error").filter(|e| !e.is_null()) {
            let message = error
                .as_str()
                .or_else(|| error.get("message").and_then(Value::as_str))
                .map(str::to_owned)
                .unwrap_or_else(|| error.to_string());
            return Err(ProviderError::Other(format!("provider error: {message}")));
        }
        if let Some(usage) = chunk.get("usage").filter(|u| u.is_object()) {
            self.usage = Some(Usage {
                input_tokens: usage["prompt_tokens"].as_u64().unwrap_or(0),
                output_tokens: usage["completion_tokens"].as_u64().unwrap_or(0),
            });
        }

        let Some(choice) = chunk["choices"].get(0) else {
            return Ok(());
        };
        let delta = &choice["delta"];

        for key in ["reasoning_content", "reasoning"] {
            if let Some(text) = delta[key].as_str() {
                if !text.is_empty() {
                    self.reasoning.push_str(text);
                    on_delta(Delta::Reasoning(text));
                }
            }
        }
        if let Some(text) = delta["content"].as_str() {
            if !text.is_empty() {
                self.route_content(text, on_delta);
            }
        }

        if let Some(calls) = delta["tool_calls"].as_array() {
            for (position, call) in calls.iter().enumerate() {
                let index = call["index"]
                    .as_u64()
                    .map(|i| i as usize)
                    .unwrap_or(position);
                let slot = self.calls.entry(index).or_default();
                if slot.id.is_empty() {
                    if let Some(id) = call["id"].as_str() {
                        slot.id = id.to_owned();
                    }
                }
                if slot.name.is_empty() {
                    if let Some(name) = call["function"]["name"].as_str() {
                        slot.name = name.to_owned();
                    }
                }
                if let Some(fragment) = call["function"]["arguments"].as_str() {
                    slot.arguments.push_str(fragment);
                }
            }
        }

        if let Some(reason) = choice["finish_reason"].as_str() {
            self.finish = Some(reason.to_owned());
        }
        if self.content.len().saturating_add(self.reasoning.len()) > MAX_RESPONSE_BYTES {
            return Err(ProviderError::Malformed(
                "the provider's response is too large".into(),
            ));
        }
        Ok(())
    }

    /// Sends answer text, moving anything between `<think>` tags to the reasoning channel.
    fn route_content(&mut self, text: &str, on_delta: &mut dyn FnMut(Delta<'_>)) {
        let mut rest = std::mem::take(&mut self.pending);
        rest.push_str(text);
        loop {
            let tag = if self.in_think {
                THINK_CLOSE
            } else {
                THINK_OPEN
            };
            if let Some(at) = rest.find(tag) {
                let before = rest[..at].to_owned();
                self.emit(&before, on_delta);
                rest = rest[at + tag.len()..].to_owned();
                self.in_think = !self.in_think;
                continue;
            }
            let keep = partial_tag_suffix(&rest, tag);
            let split = rest.len() - keep;
            let ready = rest[..split].to_owned();
            self.emit(&ready, on_delta);
            self.pending = rest[split..].to_owned();
            return;
        }
    }

    fn emit(&mut self, text: &str, on_delta: &mut dyn FnMut(Delta<'_>)) {
        if text.is_empty() {
            return;
        }
        if self.in_think {
            self.reasoning.push_str(text);
            on_delta(Delta::Reasoning(text));
        } else {
            self.content.push_str(text);
            on_delta(Delta::Text(text));
        }
    }

    /// Releases anything held back at the end of the stream.
    fn flush(&mut self, on_delta: &mut dyn FnMut(Delta<'_>)) {
        let rest = std::mem::take(&mut self.pending);
        self.emit(&rest, on_delta);
    }

    fn finish(self) -> Result<CompletionResponse, ProviderError> {
        let mut tool_calls = Vec::with_capacity(self.calls.len());
        for (index, call) in self.calls {
            if call.name.is_empty() {
                return Err(ProviderError::Malformed(format!(
                    "tool call {index} arrived without a name"
                )));
            }
            let id = if call.id.is_empty() {
                format!("call_{index}")
            } else {
                call.id
            };
            tool_calls.push(ToolCall {
                id,
                name: call.name,
                arguments: call.arguments,
            });
        }

        let stop = match self.finish.as_deref() {
            Some("length") => StopReason::MaxTokens,
            Some("stop") => StopReason::EndTurn,
            Some("tool_calls" | "function_call") => StopReason::ToolUse,
            Some(other) => StopReason::Other(other.to_owned()),
            None if tool_calls.is_empty() => StopReason::EndTurn,
            None => StopReason::ToolUse,
        };

        Ok(CompletionResponse {
            content: self.content,
            reasoning: self.reasoning,
            tool_calls,
            usage: self.usage,
            stop,
        })
    }
}

/// The length of the end of `text` that could be the beginning of `tag`.
fn partial_tag_suffix(text: &str, tag: &str) -> usize {
    (1..tag.len())
        .rev()
        .find(|&k| text.ends_with(&tag[..k]))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Read, Write};
    use std::net::TcpListener;

    /// Returns (response, answer text streamed, reasoning streamed).
    fn run(sse: &str) -> (Result<CompletionResponse, ProviderError>, String, String) {
        let mut text = String::new();
        let mut reasoning = String::new();
        let result = parse_stream(
            Cursor::new(sse.as_bytes().to_vec()),
            &mut |delta| match delta {
                Delta::Text(t) => text.push_str(t),
                Delta::Reasoning(r) => reasoning.push_str(r),
            },
            &CancelToken::new(),
        );
        (result, text, reasoning)
    }

    #[test]
    fn streams_text_and_usage() {
        let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"Hel\"}}]}\n\n\
                   data: {\"choices\":[{\"delta\":{\"content\":\"lo\"},\"finish_reason\":\"stop\"}]}\n\n\
                   data: {\"choices\":[],\"usage\":{\"prompt_tokens\":12,\"completion_tokens\":2}}\n\n\
                   data: [DONE]\n\n";
        let (result, streamed, reasoning) = run(sse);
        let response = result.unwrap();
        assert_eq!(response.content, "Hello");
        assert_eq!(streamed, "Hello");
        assert!(reasoning.is_empty());
        assert_eq!(response.stop, StopReason::EndTurn);
        assert_eq!(
            response.usage,
            Some(Usage {
                input_tokens: 12,
                output_tokens: 2
            })
        );
    }

    #[test]
    fn reasoning_fields_stream_separately_from_the_answer() {
        let sse = "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"first \"}}]}\n\n\
                   data: {\"choices\":[{\"delta\":{\"reasoning\":\"then\"}}]}\n\n\
                   data: {\"choices\":[{\"delta\":{\"content\":\"answer\"},\"finish_reason\":\"stop\"}]}\n\n\
                   data: [DONE]\n\n";
        let (result, text, reasoning) = run(sse);
        let response = result.unwrap();
        assert_eq!(response.reasoning, "first then");
        assert_eq!(response.content, "answer");
        assert_eq!(reasoning, "first then");
        assert_eq!(text, "answer");
    }

    #[test]
    fn think_tags_split_across_chunks_go_to_reasoning() {
        let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"<thi\"}}]}\n\n\
                   data: {\"choices\":[{\"delta\":{\"content\":\"nk>weigh it\"}}]}\n\n\
                   data: {\"choices\":[{\"delta\":{\"content\":\" up</th\"}}]}\n\n\
                   data: {\"choices\":[{\"delta\":{\"content\":\"ink>Done.\"},\"finish_reason\":\"stop\"}]}\n\n\
                   data: [DONE]\n\n";
        let (result, text, reasoning) = run(sse);
        let response = result.unwrap();
        assert_eq!(response.reasoning, "weigh it up");
        assert_eq!(response.content, "Done.");
        assert_eq!(reasoning, "weigh it up");
        assert_eq!(text, "Done.");
    }

    #[test]
    fn a_partial_tag_that_is_not_a_tag_is_passed_through() {
        let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"a <b\"}}]}\n\n\
                   data: {\"choices\":[{\"delta\":{\"content\":\"old> c\"},\"finish_reason\":\"stop\"}]}\n\n\
                   data: [DONE]\n\n";
        let (result, text, _) = run(sse);
        assert_eq!(result.unwrap().content, "a <bold> c");
        assert_eq!(text, "a <bold> c");
    }

    #[test]
    fn reassembles_fragmented_tool_calls() {
        let sse = "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_a\",\"function\":{\"name\":\"read_file\",\"arguments\":\"{\\\"pa\"}}]}}]}\n\n\
                   data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"th\\\":\\\"a.txt\\\"}\"}}]}}]}\n\n\
                   data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":1,\"function\":{\"name\":\"list_dir\",\"arguments\":\"{}\"}}]}}]}\n\n\
                   data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n\
                   data: [DONE]\n\n";
        let (result, _, _) = run(sse);
        let response = result.unwrap();
        assert_eq!(response.stop, StopReason::ToolUse);
        assert_eq!(response.tool_calls.len(), 2);
        assert_eq!(response.tool_calls[0].id, "call_a");
        assert_eq!(response.tool_calls[0].name, "read_file");
        assert_eq!(response.tool_calls[0].arguments, "{\"path\":\"a.txt\"}");
        assert_eq!(response.tool_calls[1].name, "list_dir");
        assert_eq!(
            response.tool_calls[1].id, "call_1",
            "missing ids get a stable fallback"
        );
    }

    #[test]
    fn in_stream_errors_are_surfaced() {
        let sse = "data: {\"error\":{\"message\":\"context length exceeded\"}}\n\n";
        let (result, _, _) = run(sse);
        assert!(matches!(result, Err(ProviderError::Other(m)) if m.contains("context length")));
    }

    #[test]
    fn an_empty_or_truncated_stream_is_not_a_successful_answer() {
        let (empty, _, _) = run("");
        assert!(matches!(empty, Err(ProviderError::Transport(_))));
        let (truncated, _, _) = run("data: {\"choices\":[{\"delta\":{\"content\":\"half\"}}]}\n\n");
        assert!(matches!(truncated, Err(ProviderError::Transport(_))));
    }

    #[test]
    fn malformed_chunks_are_errors() {
        let (result, _, _) = run("data: {not json\n\n");
        assert!(matches!(result, Err(ProviderError::Malformed(_))));
    }

    #[test]
    fn accepts_a_non_streamed_json_reply_with_reasoning() {
        let body = r#"{"choices":[{"message":{"content":"whole","reasoning_content":"hmm","tool_calls":[{"id":"x","type":"function","function":{"name":"exec","arguments":"{}"}}]},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":1,"completion_tokens":1}}"#;
        let (result, text, reasoning) = run(body);
        let response = result.unwrap();
        assert_eq!(response.content, "whole");
        assert_eq!(response.reasoning, "hmm");
        assert_eq!(text, "whole");
        assert_eq!(reasoning, "hmm");
        assert_eq!(response.tool_calls[0].name, "exec");
    }

    #[test]
    fn request_body_carries_tools_and_history_but_not_reasoning() {
        let messages = vec![
            Message::User {
                content: "hi".into(),
                attachments: Vec::new(),
            },
            Message::Assistant {
                content: String::new(),
                reasoning: "private thoughts".into(),
                tool_calls: vec![ToolCall {
                    id: "c1".into(),
                    name: "exec".into(),
                    arguments: "{}".into(),
                }],
                stats: None,
            },
            Message::Tool {
                call_id: "c1".into(),
                name: "exec".into(),
                content: "ok".into(),
                is_error: false,
            },
        ];
        let specs = vec![typic_core::ToolSpec {
            name: "exec".into(),
            description: "run".into(),
            parameters: json!({"type": "object"}),
        }];
        let body = build_body(&CompletionRequest {
            model: "m",
            session_id: "test",
            system: Some("sys"),
            messages: &messages,
            tools: &specs,
        });
        assert_eq!(body["stream"], true);
        assert_eq!(body["messages"][0]["role"], "system");
        assert_eq!(
            body["messages"][2]["tool_calls"][0]["function"]["name"],
            "exec"
        );
        assert_eq!(body["messages"][3]["tool_call_id"], "c1");
        assert_eq!(body["tools"][0]["function"]["name"], "exec");
        assert!(!body.to_string().contains("private thoughts"));
    }

    /// Serves a fixed sequence of HTTP responses on a loopback socket, one per connection,
    /// and returns the raw requests it saw.
    fn serve_sequence(
        responses: Vec<(&'static str, &'static str)>,
    ) -> (String, thread::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            let mut requests = Vec::new();
            for (status, body) in responses {
                let (mut stream, _) = listener.accept().unwrap();
                requests.push(read_request(&mut stream));
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(response.as_bytes()).unwrap();
            }
            requests
        });
        (format!("http://{addr}/v1"), handle)
    }

    fn read_request(stream: &mut std::net::TcpStream) -> String {
        let mut request = Vec::new();
        let mut chunk = [0u8; 1024];
        loop {
            let read = stream.read(&mut chunk).unwrap();
            if read == 0 {
                break;
            }
            request.extend_from_slice(&chunk[..read]);
            let text = String::from_utf8_lossy(&request).to_string();
            if let Some(head_end) = text.find("\r\n\r\n") {
                let length = text[..head_end]
                    .lines()
                    .find_map(|l| {
                        let lower = l.to_ascii_lowercase();
                        lower
                            .strip_prefix("content-length:")
                            .map(|v| v.trim().to_owned())
                    })
                    .and_then(|v| v.parse::<usize>().ok())
                    .unwrap_or(0);
                if request.len() >= head_end + 4 + length {
                    break;
                }
            }
        }
        String::from_utf8_lossy(&request).to_string()
    }

    fn request_against(
        base_url: String,
        max_retries: u32,
    ) -> Result<CompletionResponse, ProviderError> {
        let provider = OpenAiCompatible::new(OpenAiConfig {
            id: "test".into(),
            base_url,
            api_key: Some("secret-key".into()),
            headers: Default::default(),
            connect_timeout: Duration::from_secs(5),
            request_timeout: Duration::from_secs(10),
            max_retries,
        });
        let messages = [Message::User {
            content: "ping".into(),
            attachments: Vec::new(),
        }];
        provider.complete(
            &CompletionRequest {
                model: "m",
                session_id: "test",
                system: None,
                messages: &messages,
                tools: &[],
            },
            &mut |_| {},
            &CancelToken::new(),
        )
    }

    #[test]
    fn end_to_end_over_http_with_auth_header() {
        let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"pong\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
        let (base, server) = serve_sequence(vec![("200 OK", sse)]);
        let response = request_against(base, 0).unwrap();
        assert_eq!(response.content, "pong");

        let seen = server.join().unwrap();
        assert_eq!(seen.len(), 1);
        assert!(seen[0].starts_with("POST /v1/chat/completions"));
        assert!(seen[0].contains("Bearer secret-key"));
        assert!(seen[0].contains("\"stream\":true"));
    }

    #[test]
    fn transient_server_errors_are_retried_before_any_output() {
        let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
        let (base, server) =
            serve_sequence(vec![("503 Service Unavailable", "busy"), ("200 OK", sse)]);
        let response = request_against(base, 2).unwrap();
        assert_eq!(response.content, "ok");
        assert_eq!(server.join().unwrap().len(), 2, "one retry after the 503");
    }

    #[test]
    fn authentication_failures_are_not_retried() {
        let (base, server) = serve_sequence(vec![("401 Unauthorized", "{\"error\":\"bad key\"}")]);
        let result = request_against(base, 3);
        assert!(matches!(
            result,
            Err(ProviderError::Http { status: 401, .. })
        ));
        assert_eq!(server.join().unwrap().len(), 1);
    }
    #[test]
    fn an_image_becomes_an_image_url_content_part() {
        let messages = [Message::User {
            content: "what is this?".into(),
            attachments: vec![typic_core::Attachment {
                name: "shot.png".into(),
                mime: "image/png".into(),
                data: "AQID".into(),
            }],
        }];
        let body = build_body(&CompletionRequest {
            model: "m",
            session_id: "s",
            system: None,
            messages: &messages,
            tools: &[],
        });
        let content = &body["messages"][0]["content"];
        assert_eq!(content[0]["type"], "text");
        assert_eq!(content[1]["type"], "image_url");
        assert!(
            content[1]["image_url"]["url"]
                .as_str()
                .unwrap()
                .starts_with("data:image/png;base64,")
        );
    }
}
