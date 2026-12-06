//! Conversation messages in the runtime's internal representation.

use serde::{Deserialize, Serialize};

/// A file attached to a user message. `data` is base64, stored with the history so a replay
/// sends the same bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    pub name: String,
    pub mime: String,
    pub data: String,
}

/// One entry in a conversation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "snake_case")]
pub enum Message {
    System {
        content: String,
    },
    User {
        content: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<Attachment>,
    },
    Assistant {
        content: String,
        /// The model's reasoning trace, kept for display. It is not sent back to providers.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        reasoning: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        tool_calls: Vec<ToolCall>,
        /// Timing and token counts for the response that produced this message.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stats: Option<ModelStats>,
    },
    /// The result of a tool call. Every tool call in an assistant message must be
    /// answered by a matching `Tool` message, even when cancelled, or providers reject
    /// the history.
    Tool {
        call_id: String,
        name: String,
        content: String,
        is_error: bool,
    },
}

impl Message {
    /// Approximate size in bytes, used for context budgeting.
    pub fn approx_bytes(&self) -> usize {
        match self {
            Message::System { content } => content.len(),
            Message::User {
                content,
                attachments,
            } => content.len() + attachments.iter().map(|a| a.data.len()).sum::<usize>(),
            Message::Assistant {
                content,
                tool_calls,
                ..
            } => {
                content.len()
                    + tool_calls
                        .iter()
                        .map(|c| c.name.len() + c.arguments.len() + c.id.len())
                        .sum::<usize>()
            }
            Message::Tool { content, name, .. } => content.len() + name.len(),
        }
    }
}

/// A request from the model to invoke a tool.
///
/// `arguments` is kept as the raw JSON text the model produced, so it can be echoed
/// back to the provider verbatim.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

/// What one model response cost: how long it took and how many tokens moved.
///
/// Token counts come from the provider when it reports them. Otherwise they are estimated
/// from text length, and `estimated` says so.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ModelStats {
    /// Milliseconds from sending the request to the first output. `None` if none arrived.
    #[serde(default)]
    pub ttft_ms: Option<u64>,
    /// Milliseconds from sending the request to the end of the response.
    pub total_ms: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    #[serde(default)]
    pub estimated: bool,
}

/// Token accounting reported by a provider.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
}
