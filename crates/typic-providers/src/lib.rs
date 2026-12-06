//! Model providers for Typic.
//!
//! * [`OpenAiCompatible`] speaks the chat-completions protocol with server-sent-event
//!   streaming. It works with OpenAI and with most local or gateway servers.
//! * [`EchoProvider`] is deterministic and needs no network. It is for development,
//!   demos, and end-to-end tests, and can request tool calls on demand.
//!
//! Adding a provider means implementing `typic_core::Provider`. Nothing else in the
//! workspace has to change.

pub mod anthropic;
pub mod echo;
pub mod openai;

pub use anthropic::{Anthropic, AnthropicConfig};
pub use echo::EchoProvider;
pub use openai::{OpenAiCompatible, OpenAiConfig};
