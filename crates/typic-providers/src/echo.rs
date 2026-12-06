//! A deterministic provider for development and tests.
//!
//! * Plain user text is echoed back, streamed word by word, after a short reasoning trace.
//! * A user message of the form `tool:<name> <json arguments>` makes the model request
//!   that tool, which lets the whole pipeline (permissions, execution, history) be
//!   exercised without a real model.
//! * After a tool result, it summarises that result and ends the turn.

use serde_json::Value;

use typic_core::{
    CancelToken, CompletionRequest, CompletionResponse, Delta, Message, Provider, ProviderError,
    StopReason, ToolCall,
};

pub struct EchoProvider {
    id: String,
}

impl EchoProvider {
    pub fn new(id: impl Into<String>) -> Self {
        Self { id: id.into() }
    }
}

enum Reply {
    Text(String),
    Call(ToolCall),
}

impl Provider for EchoProvider {
    fn id(&self) -> &str {
        &self.id
    }

    fn complete(
        &self,
        request: &CompletionRequest<'_>,
        on_delta: &mut dyn FnMut(Delta<'_>),
        cancel: &CancelToken,
    ) -> Result<CompletionResponse, ProviderError> {
        let reply = match request.messages.last() {
            Some(Message::Tool {
                name,
                content,
                is_error,
                ..
            }) => Reply::Text(format!(
                "tool `{name}` returned{}:\n{}",
                if *is_error { " an error" } else { "" },
                preview(content, 500)
            )),
            Some(Message::User { content, .. }) => match parse_directive(content) {
                Some(Ok((name, arguments))) => Reply::Call(ToolCall {
                    id: format!("echo-{}", request.messages.len()),
                    name,
                    arguments,
                }),
                Some(Err(message)) => Reply::Text(message),
                None => Reply::Text(format!("echo: {content}")),
            },
            _ => Reply::Text("echo: (nothing to echo)".to_owned()),
        };

        // A demo reasoning trace, so the reasoning display can be seen without a real model.
        let reasoning = format!(
            "(demo) the request has {} messages; answering from the last one.",
            request.messages.len()
        );
        for chunk in reasoning.split_inclusive(' ') {
            if cancel.is_cancelled() {
                return Err(ProviderError::Cancelled);
            }
            on_delta(Delta::Reasoning(chunk));
        }

        match reply {
            Reply::Text(text) => {
                for chunk in text.split_inclusive(' ') {
                    if cancel.is_cancelled() {
                        return Err(ProviderError::Cancelled);
                    }
                    on_delta(Delta::Text(chunk));
                }
                Ok(CompletionResponse {
                    content: text,
                    reasoning,
                    tool_calls: Vec::new(),
                    usage: None,
                    stop: StopReason::EndTurn,
                })
            }
            Reply::Call(call) => Ok(CompletionResponse {
                content: String::new(),
                reasoning,
                tool_calls: vec![call],
                usage: None,
                stop: StopReason::ToolUse,
            }),
        }
    }
}

/// Parses `tool:<name> <json>`. Returns `None` for ordinary text.
fn parse_directive(text: &str) -> Option<Result<(String, String), String>> {
    let rest = text.trim().strip_prefix("tool:")?;
    let (name, arguments) = match rest.split_once(char::is_whitespace) {
        Some((name, arguments)) => (name, arguments.trim()),
        None => (rest.trim(), ""),
    };
    if name.is_empty() {
        return Some(Err("echo: directive is missing a tool name".to_owned()));
    }
    let arguments = if arguments.is_empty() {
        "{}"
    } else {
        arguments
    };
    if serde_json::from_str::<Value>(arguments).is_err() {
        return Some(Err(format!(
            "echo: arguments for `{name}` are not valid JSON"
        )));
    }
    Some(Ok((name.to_owned(), arguments.to_owned())))
}

fn preview(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_owned()
    } else {
        let mut out: String = text.chars().take(max).collect();
        out.push('…');
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn complete(messages: &[Message]) -> (CompletionResponse, String, String) {
        let provider = EchoProvider::new("echo");
        let mut text = String::new();
        let mut reasoning = String::new();
        let request = CompletionRequest {
            model: "echo",
            session_id: "test",
            system: None,
            messages,
            tools: &[],
        };
        let response = provider
            .complete(
                &request,
                &mut |delta| match delta {
                    Delta::Text(t) => text.push_str(t),
                    Delta::Reasoning(r) => reasoning.push_str(r),
                },
                &CancelToken::new(),
            )
            .unwrap();
        (response, text, reasoning)
    }

    #[test]
    fn echoes_plain_text_as_a_stream_with_a_reasoning_trace() {
        let (response, streamed, reasoning) = complete(&[Message::User {
            content: "hello there".into(),
            attachments: Vec::new(),
        }]);
        assert_eq!(response.content, "echo: hello there");
        assert_eq!(streamed, response.content);
        assert_eq!(reasoning, response.reasoning);
        assert!(reasoning.starts_with("(demo)"));
        assert!(response.tool_calls.is_empty());
    }

    #[test]
    fn directive_requests_a_tool_call() {
        let (response, _, _) = complete(&[Message::User {
            content: r#"tool:read_file {"path": "a.txt"}"#.into(),
            attachments: Vec::new(),
        }]);
        assert_eq!(response.tool_calls.len(), 1);
        assert_eq!(response.tool_calls[0].name, "read_file");
        assert_eq!(response.tool_calls[0].arguments, r#"{"path": "a.txt"}"#);
        assert_eq!(response.stop, StopReason::ToolUse);
    }

    #[test]
    fn bad_directive_arguments_are_reported_as_text() {
        let (response, _, _) = complete(&[Message::User {
            content: "tool:exec {nope".into(),
            attachments: Vec::new(),
        }]);
        assert!(response.tool_calls.is_empty());
        assert!(response.content.contains("not valid JSON"));
    }

    #[test]
    fn summarises_tool_results() {
        let (response, _, _) = complete(&[
            Message::User {
                content: "tool:exec {}".into(),
                attachments: Vec::new(),
            },
            Message::Tool {
                call_id: "c".into(),
                name: "exec".into(),
                content: "exit status: 0".into(),
                is_error: false,
            },
        ]);
        assert!(response.content.starts_with("tool `exec` returned:"));
    }
}
