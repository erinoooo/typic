//! Provider for Anthropic's Messages API.
//!
//! Sends `POST {base_url}/messages` with `stream: true` and reads the server-sent events as they
//! arrive, so text reaches the user while it is generated. Tool use arrives as content blocks
//! whose JSON input is streamed in fragments; those are reassembled here. Like the other
//! providers, a request is retried only for failures that happen before any output was shown.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read};
use std::time::Duration;

use serde_json::{Value, json};

use typic_core::{
    CancelToken, CompletionRequest, CompletionResponse, Delta, Message, Provider, ProviderError,
    StopReason, ToolCall, Usage,
};

use crate::openai::{
    MAX_ERROR_BODY, MAX_RESPONSE_BYTES, MAX_STREAM_LINE, backoff, sleep_unless_cancelled,
    transport, transport_io, truncate,
};

/// The version of the Messages API this client was written against.
pub const API_VERSION: &str = "2023-06-01";
/// The reply limit when the model's own is not known. Long answers continue in the next turn.
const MAX_TOKENS: u64 = 8192;
/// The most a configured limit is allowed to ask for in one reply, so one response stays
/// bounded in time and memory even for models that could write far more.
const MAX_TOKENS_CEILING: u64 = 32_000;

/// Connection settings for one Anthropic endpoint. The key is supplied by the caller.
#[derive(Debug, Clone)]
pub struct AnthropicConfig {
    pub id: String,
    /// The API root, for example `https://api.anthropic.com/v1`.
    pub base_url: String,
    pub api_key: Option<String>,
    /// Extra request headers, for a provider that needs more than its native auth header.
    pub headers: std::collections::BTreeMap<String, String>,
    pub connect_timeout: Duration,
    pub request_timeout: Duration,
    pub max_retries: u32,
    /// The model's own reply limit, from the catalogue. `None` uses a safe default.
    pub max_output_tokens: Option<u64>,
}

impl AnthropicConfig {
    /// The `max_tokens` sent with each request.
    pub fn reply_limit(&self) -> u64 {
        self.max_output_tokens
            .filter(|n| *n > 0)
            .map_or(MAX_TOKENS, |n| n.min(MAX_TOKENS_CEILING))
    }
}

pub struct Anthropic {
    config: AnthropicConfig,
    agent: ureq::Agent,
}

impl Anthropic {
    pub fn new(config: AnthropicConfig) -> Self {
        let agent = ureq::Agent::config_builder()
            .timeout_connect(Some(config.connect_timeout))
            .timeout_global(Some(config.request_timeout))
            .http_status_as_error(false)
            .build()
            .into();
        Self { config, agent }
    }

    fn endpoint(&self) -> String {
        format!("{}/messages", self.config.base_url.trim_end_matches('/'))
    }

    fn attempt(
        &self,
        body: &[u8],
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
            .header("anthropic-version", API_VERSION)
            .header("User-Agent", concat!("typic/", env!("CARGO_PKG_VERSION")));
        for (name, value) in &self.config.headers {
            request = request.header(name.as_str(), value.as_str());
        }
        if let Some(key) = &self.config.api_key {
            request = request.header("x-api-key", key.as_str());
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

impl Provider for Anthropic {
    fn id(&self) -> &str {
        &self.config.id
    }

    fn complete(
        &self,
        request: &CompletionRequest<'_>,
        on_delta: &mut dyn FnMut(Delta<'_>),
        cancel: &CancelToken,
    ) -> Result<CompletionResponse, ProviderError> {
        let body = serde_json::to_vec(&build_body(request, self.config.reply_limit()))
            .map_err(|e| ProviderError::Other(format!("cannot encode request: {e}")))?;
        let mut attempt = 0;
        loop {
            let mut emitted = false;
            let result = {
                let mut forward = |delta: Delta<'_>| {
                    emitted = true;
                    on_delta(delta);
                };
                self.attempt(&body, &mut forward, cancel)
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

/// Builds the Messages request. System text goes in its own field. Consecutive tool results are
/// grouped into one user turn, as the API requires, and assistant tool calls become `tool_use`
/// blocks with their arguments parsed back into JSON.
pub(crate) fn build_body(request: &CompletionRequest<'_>, max_tokens: u64) -> Value {
    let mut messages: Vec<Value> = Vec::new();
    for message in request.messages {
        let (role, block) = match message {
            Message::System { .. } => continue,
            Message::User {
                content,
                attachments,
            } => {
                let mut blocks = Vec::new();
                if !content.trim().is_empty() {
                    blocks.push(json!({"type": "text", "text": content}));
                }
                for attachment in attachments {
                    if attachment.mime.starts_with("image/") {
                        blocks.push(json!({
                            "type": "image",
                            "source": {
                                "type": "base64",
                                "media_type": attachment.mime,
                                "data": attachment.data,
                            }
                        }));
                    } else if attachment.mime == "application/pdf" {
                        blocks.push(json!({
                            "type": "document",
                            "source": {
                                "type": "base64",
                                "media_type": "application/pdf",
                                "data": attachment.data,
                            },
                            "title": attachment.name,
                        }));
                    } else {
                        blocks.push(json!({
                            "type": "text",
                            "text": format!("[attached file {} ({})]", attachment.name, attachment.mime)
                        }));
                    }
                }
                for block in blocks {
                    push_block(&mut messages, "user", block);
                }
                continue;
            }
            Message::Assistant {
                content,
                tool_calls,
                ..
            } => {
                let mut blocks = Vec::new();
                if !content.trim().is_empty() {
                    blocks.push(json!({"type": "text", "text": content}));
                }
                for call in tool_calls {
                    blocks.push(json!({
                        "type": "tool_use",
                        "id": call.id,
                        "name": call.name,
                        "input": serde_json::from_str::<Value>(&call.arguments)
                            .ok()
                            .filter(Value::is_object)
                            .unwrap_or_else(|| json!({})),
                    }));
                }
                if blocks.is_empty() {
                    continue;
                }
                for block in blocks {
                    push_block(&mut messages, "assistant", block);
                }
                continue;
            }
            Message::Tool {
                call_id,
                content,
                is_error,
                ..
            } => (
                "user",
                json!({
                    "type": "tool_result",
                    "tool_use_id": call_id,
                    "content": content,
                    "is_error": is_error,
                }),
            ),
        };
        push_block(&mut messages, role, block);
    }

    let mut body = json!({
        "model": request.model,
        "max_tokens": max_tokens,
        "stream": true,
        "messages": messages,
    });
    if let Some(system) = request.system {
        body["system"] = json!(system);
    }
    if !request.tools.is_empty() {
        body["tools"] = Value::Array(
            request
                .tools
                .iter()
                .map(|tool| {
                    json!({
                        "name": tool.name,
                        "description": tool.description,
                        "input_schema": tool.parameters,
                    })
                })
                .collect(),
        );
    }
    body
}

/// Appends a content block to the last message when it has the same role, otherwise starts a
/// new message. This keeps consecutive tool results in one turn.
fn push_block(messages: &mut Vec<Value>, role: &str, block: Value) {
    if let Some(last) = messages.last_mut() {
        if last["role"] == role {
            if let Some(content) = last["content"].as_array_mut() {
                content.push(block);
                return;
            }
        }
    }
    messages.push(json!({"role": role, "content": [block]}));
}

/// Reads the event stream to its `message_stop`.
pub(crate) fn parse_stream<R: BufRead>(
    mut reader: R,
    on_delta: &mut dyn FnMut(Delta<'_>),
    cancel: &CancelToken,
) -> Result<CompletionResponse, ProviderError> {
    let mut acc = Accumulator::default();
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
        let Some(data) = line.trim().strip_prefix("data:") else {
            // `event:` names and blank separators carry nothing needed here; each `data:` line
            // names its own type.
            continue;
        };
        let event: Value = serde_json::from_str(data.trim_start())
            .map_err(|e| ProviderError::Malformed(format!("bad stream event: {e}")))?;
        if acc.apply(&event, on_delta)? {
            return acc.finish();
        }
    }
    Err(ProviderError::Malformed(
        "the stream ended before the message was complete".into(),
    ))
}

#[derive(Default)]
enum Block {
    #[default]
    Other,
    Text,
    Thinking,
    Tool {
        id: String,
        name: String,
        json: String,
    },
}

#[derive(Default)]
struct Accumulator {
    text: String,
    reasoning: String,
    blocks: BTreeMap<u64, Block>,
    /// Tool calls in the order their blocks started.
    tools: Vec<(u64, ToolCall)>,
    stop: Option<StopReason>,
    input_tokens: u64,
    output_tokens: u64,
}

impl Accumulator {
    /// Applies one event. Returns `true` once the message is complete.
    fn apply(
        &mut self,
        event: &Value,
        on_delta: &mut dyn FnMut(Delta<'_>),
    ) -> Result<bool, ProviderError> {
        match event["type"].as_str().unwrap_or("") {
            "message_start" => {
                self.input_tokens = event["message"]["usage"]["input_tokens"]
                    .as_u64()
                    .unwrap_or(0);
            }
            "content_block_start" => {
                let index = event["index"].as_u64().unwrap_or(0);
                let block = &event["content_block"];
                let kind = match block["type"].as_str() {
                    Some("text") => Block::Text,
                    Some("thinking") => Block::Thinking,
                    Some("tool_use") => Block::Tool {
                        id: block["id"].as_str().unwrap_or("").to_owned(),
                        name: block["name"].as_str().unwrap_or("").to_owned(),
                        json: String::new(),
                    },
                    _ => Block::Other,
                };
                self.blocks.insert(index, kind);
            }
            "content_block_delta" => {
                let index = event["index"].as_u64().unwrap_or(0);
                let delta = &event["delta"];
                match delta["type"].as_str() {
                    Some("text_delta") => {
                        let text = delta["text"].as_str().unwrap_or("");
                        self.text.push_str(text);
                        on_delta(Delta::Text(text));
                    }
                    Some("thinking_delta") => {
                        let text = delta["thinking"].as_str().unwrap_or("");
                        self.reasoning.push_str(text);
                        on_delta(Delta::Reasoning(text));
                    }
                    Some("input_json_delta") => {
                        if let Some(Block::Tool { json, .. }) = self.blocks.get_mut(&index) {
                            json.push_str(delta["partial_json"].as_str().unwrap_or(""));
                        }
                    }
                    _ => {}
                }
            }
            "content_block_stop" => {
                let index = event["index"].as_u64().unwrap_or(0);
                if let Some(Block::Tool { id, name, json }) = self.blocks.remove(&index) {
                    let arguments = if json.trim().is_empty() {
                        "{}".to_owned()
                    } else {
                        json
                    };
                    self.tools.push((
                        index,
                        ToolCall {
                            id,
                            name,
                            arguments,
                        },
                    ));
                }
            }
            "message_delta" => {
                if let Some(reason) = event["delta"]["stop_reason"].as_str() {
                    self.stop = Some(match reason {
                        "end_turn" | "stop_sequence" => StopReason::EndTurn,
                        "tool_use" => StopReason::ToolUse,
                        "max_tokens" => StopReason::MaxTokens,
                        other => StopReason::Other(other.to_owned()),
                    });
                }
                if let Some(output) = event["usage"]["output_tokens"].as_u64() {
                    self.output_tokens = output;
                }
            }
            "message_stop" => return Ok(true),
            "error" => {
                let kind = event["error"]["type"].as_str().unwrap_or("");
                let message = event["error"]["message"]
                    .as_str()
                    .unwrap_or("unknown error");
                return Err(match kind {
                    "overloaded_error" => ProviderError::Http {
                        status: 529,
                        body: message.to_owned(),
                    },
                    "rate_limit_error" => ProviderError::Http {
                        status: 429,
                        body: message.to_owned(),
                    },
                    _ => ProviderError::Other(format!("the service reported an error: {message}")),
                });
            }
            _ => {}
        }
        if self.text.len().saturating_add(self.reasoning.len()) > MAX_RESPONSE_BYTES {
            return Err(ProviderError::Malformed(
                "the provider's response is too large".into(),
            ));
        }
        Ok(false)
    }

    fn finish(mut self) -> Result<CompletionResponse, ProviderError> {
        self.tools.sort_by_key(|(index, _)| *index);
        let usage = (self.input_tokens > 0 || self.output_tokens > 0).then_some(Usage {
            input_tokens: self.input_tokens,
            output_tokens: self.output_tokens,
        });
        Ok(CompletionResponse {
            content: self.text,
            reasoning: self.reasoning,
            tool_calls: self.tools.into_iter().map(|(_, call)| call).collect(),
            usage,
            stop: self.stop.unwrap_or(StopReason::EndTurn),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use typic_core::ToolSpec;

    fn run(events: &[&str]) -> (Result<CompletionResponse, ProviderError>, String) {
        let stream: String = events
            .iter()
            .map(|e| format!("event: x\ndata: {e}\n\n"))
            .collect();
        let mut streamed = String::new();
        let cancel = CancelToken::new();
        let result = parse_stream(
            BufReader::new(stream.as_bytes()),
            &mut |delta| {
                if let Delta::Text(text) = delta {
                    streamed.push_str(text);
                }
            },
            &cancel,
        );
        (result, streamed)
    }

    #[test]
    fn streams_text_and_usage_until_the_message_stops() {
        let (result, streamed) = run(&[
            r#"{"type":"message_start","message":{"usage":{"input_tokens":12}}}"#,
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#,
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hel"}}"#,
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"lo"}}"#,
            r#"{"type":"content_block_stop","index":0}"#,
            r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":4}}"#,
            r#"{"type":"message_stop"}"#,
        ]);
        let response = result.unwrap();
        assert_eq!(streamed, "Hello");
        assert_eq!(response.content, "Hello");
        assert_eq!(response.stop, StopReason::EndTurn);
        assert_eq!(
            response.usage,
            Some(Usage {
                input_tokens: 12,
                output_tokens: 4
            })
        );
    }

    #[test]
    fn thinking_is_reported_as_reasoning_not_as_answer() {
        let cancel = CancelToken::new();
        let stream = "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"hmm\"}}\n\ndata: {\"type\":\"message_stop\"}\n\n";
        let mut reasoning = String::new();
        let response = parse_stream(
            BufReader::new(stream.as_bytes()),
            &mut |d| {
                if let Delta::Reasoning(text) = d {
                    reasoning.push_str(text);
                }
            },
            &cancel,
        )
        .unwrap();
        assert_eq!(reasoning, "hmm");
        assert!(response.content.is_empty());
    }

    #[test]
    fn tool_input_arrives_in_fragments_and_is_reassembled() {
        let (result, _) = run(&[
            r#"{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_1","name":"read_file","input":{}}}"#,
            r#"{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"pa"}}"#,
            r#"{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"th\":\"a.txt\"}"}}"#,
            r#"{"type":"content_block_stop","index":1}"#,
            r#"{"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":9}}"#,
            r#"{"type":"message_stop"}"#,
        ]);
        let response = result.unwrap();
        assert_eq!(response.stop, StopReason::ToolUse);
        assert_eq!(response.tool_calls.len(), 1);
        assert_eq!(response.tool_calls[0].id, "toolu_1");
        assert_eq!(response.tool_calls[0].name, "read_file");
        assert_eq!(response.tool_calls[0].arguments, r#"{"path":"a.txt"}"#);
    }

    #[test]
    fn overload_and_rate_limit_errors_are_retryable_statuses() {
        let (overloaded, _) =
            run(&[r#"{"type":"error","error":{"type":"overloaded_error","message":"busy"}}"#]);
        assert!(overloaded.unwrap_err().is_retryable());
        let (limited, _) =
            run(&[r#"{"type":"error","error":{"type":"rate_limit_error","message":"slow down"}}"#]);
        assert!(limited.unwrap_err().is_retryable());
        let (other, _) =
            run(&[r#"{"type":"error","error":{"type":"invalid_request_error","message":"bad"}}"#]);
        assert!(!other.unwrap_err().is_retryable());
    }

    #[test]
    fn a_stream_cut_short_is_an_error_not_an_answer() {
        let (result, _) = run(&[
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"half"}}"#,
        ]);
        assert!(matches!(result, Err(ProviderError::Malformed(_))));
    }

    #[test]
    fn the_request_groups_tool_results_and_maps_tools() {
        let messages = vec![
            Message::User {
                content: "read two files".into(),
                attachments: Vec::new(),
            },
            Message::Assistant {
                content: "Reading.".into(),
                reasoning: String::new(),
                tool_calls: vec![
                    ToolCall {
                        id: "a".into(),
                        name: "read_file".into(),
                        arguments: r#"{"path":"x"}"#.into(),
                    },
                    ToolCall {
                        id: "b".into(),
                        name: "read_file".into(),
                        arguments: r#"{"path":"y"}"#.into(),
                    },
                ],
                stats: None,
            },
            Message::Tool {
                call_id: "a".into(),
                name: "read_file".into(),
                content: "x!".into(),
                is_error: false,
            },
            Message::Tool {
                call_id: "b".into(),
                name: "read_file".into(),
                content: "missing".into(),
                is_error: true,
            },
        ];
        let tools = vec![ToolSpec {
            name: "read_file".into(),
            description: "read".into(),
            parameters: json!({"type": "object"}),
        }];
        let body = build_body(
            &CompletionRequest {
                model: "claude-sonnet-5-5",
                session_id: "test",
                system: Some("be brief"),
                messages: &messages,
                tools: &tools,
            },
            64_000,
        );
        assert_eq!(body["max_tokens"], 64_000);
        assert_eq!(body["system"], "be brief");
        assert_eq!(body["tools"][0]["input_schema"]["type"], "object");
        let turns = body["messages"].as_array().unwrap();
        assert_eq!(
            turns.len(),
            3,
            "user, assistant, then one user turn with both results"
        );
        assert_eq!(turns[1]["content"][1]["input"]["path"], "x");
        assert_eq!(turns[2]["content"].as_array().unwrap().len(), 2);
        assert_eq!(turns[2]["content"][1]["is_error"], true);
    }

    #[test]
    fn the_reply_limit_is_the_models_own_within_a_ceiling() {
        let config = |max_output_tokens| AnthropicConfig {
            id: "a".into(),
            base_url: "https://api.anthropic.com/v1".into(),
            api_key: None,
            headers: Default::default(),
            connect_timeout: std::time::Duration::from_secs(1),
            request_timeout: std::time::Duration::from_secs(1),
            max_retries: 0,
            max_output_tokens,
        };
        assert_eq!(config(None).reply_limit(), 8192);
        assert_eq!(config(Some(16_000)).reply_limit(), 16_000);
        assert_eq!(config(Some(128_000)).reply_limit(), 32_000);
    }
    #[test]
    fn a_pdf_becomes_a_document_block() {
        let messages = [Message::User {
            content: "read this".into(),
            attachments: vec![typic_core::Attachment {
                name: "paper.pdf".into(),
                mime: "application/pdf".into(),
                data: "AQID".into(),
            }],
        }];
        let body = build_body(
            &CompletionRequest {
                model: "m",
                session_id: "s",
                system: None,
                messages: &messages,
                tools: &[],
            },
            1024,
        );
        let blocks = body["messages"][0]["content"].as_array().unwrap();
        assert!(blocks.iter().any(|block| block["type"] == "document"));
    }
}
