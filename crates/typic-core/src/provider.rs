//! The model-provider abstraction.

use crate::cancel::CancelToken;
use crate::message::{Message, ToolCall, Usage};
use crate::tool::ToolSpec;

/// Everything a provider needs to produce the next assistant message.
#[derive(Debug, Clone, Copy)]
pub struct CompletionRequest<'a> {
    pub model: &'a str,
    /// Stable id of the conversation, for endpoints that route or cache by session.
    pub session_id: &'a str,
    pub system: Option<&'a str>,
    pub messages: &'a [Message],
    pub tools: &'a [ToolSpec],
}

/// A piece of output as it streams in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delta<'a> {
    /// Part of the answer the user reads.
    Text(&'a str),
    /// Part of the model's reasoning, when the model exposes it.
    Reasoning(&'a str),
}

/// Why the model stopped generating.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopReason {
    EndTurn,
    ToolUse,
    MaxTokens,
    Other(String),
}

/// A complete assistant response.
#[derive(Debug, Clone, PartialEq)]
pub struct CompletionResponse {
    pub content: String,
    pub reasoning: String,
    pub tool_calls: Vec<ToolCall>,
    pub usage: Option<Usage>,
    pub stop: StopReason,
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ProviderError {
    /// Network-level failure; usually worth retrying.
    #[error("transport error: {0}")]
    Transport(String),
    #[error("provider returned HTTP {status}: {body}")]
    Http { status: u16, body: String },
    #[error("malformed provider response: {0}")]
    Malformed(String),
    #[error("cancelled")]
    Cancelled,
    #[error("{0}")]
    Other(String),
}

impl ProviderError {
    /// Whether retrying the same request might succeed.
    pub fn is_retryable(&self) -> bool {
        match self {
            ProviderError::Transport(_) => true,
            ProviderError::Http { status, .. } => *status == 429 || *status >= 500,
            _ => false,
        }
    }
}

/// A model backend.
///
/// Implementations report output through `on_delta` as it arrives and return the complete
/// response once generation ends. They must check `cancel` regularly and return
/// [`ProviderError::Cancelled`] promptly when it is set.
pub trait Provider: Send + Sync {
    /// Stable identifier used in configuration and sessions, e.g. `"local"`.
    fn id(&self) -> &str;

    fn complete(
        &self,
        request: &CompletionRequest<'_>,
        on_delta: &mut dyn FnMut(Delta<'_>),
        cancel: &CancelToken,
    ) -> Result<CompletionResponse, ProviderError>;
}
