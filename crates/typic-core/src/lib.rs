//! Provider-agnostic agent runtime.
//!
//! The crate is organised around four extension points, each a trait:
//!
//! * [`provider::Provider`] — a model backend. The runtime never knows which vendor it talks to.
//! * [`tool::Tool`] — a capability the model may invoke, gated by a [`permission::Capability`].
//! * [`runtime::Host`] — the embedding application: receives events, persists messages,
//!   and answers permission questions.
//! * [`store::SessionStore`] — where conversations are kept.
//!
//! A turn is driven by [`runtime::Runtime::run_turn`]: the model is asked for a response,
//! requested tool calls are checked against the permission policy and executed, and the
//! loop repeats until the model answers without requesting tools, a limit is hit, or the
//! turn is cancelled.

pub mod cancel;
pub mod event;
pub mod ids;
pub mod instructions;
pub mod mcp;
pub mod message;
pub mod permission;
pub mod provider;
pub mod runtime;
pub mod session;
pub mod skills;
pub mod store;
pub mod tool;
pub mod tools;
pub mod undo;

pub use cancel::CancelToken;
pub use event::{Event, TurnOutcome};
pub use message::{Attachment, Message, ModelStats, ToolCall, Usage};
pub use permission::{Capability, Mode, PermissionPolicy, PermissionRequest, PermissionRule};
pub use provider::{
    CompletionRequest, CompletionResponse, Delta, Provider, ProviderError, StopReason,
};
pub use runtime::{Host, Limits, Runtime};
pub use session::{AgentMode, Checkpoint, PlanStatus, PlanStep, Session, SessionMeta};
pub use store::{SessionStore, StoreError};
pub use tool::{Tool, ToolContext, ToolError, ToolOutput, ToolRegistry, ToolSpec};
pub use tools::ToolSettings;
pub use undo::UndoLog;

#[cfg(test)]
pub(crate) mod test_util {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    /// A uniquely named scratch directory, removed on drop.
    pub(crate) struct TempDir(PathBuf);

    impl TempDir {
        pub(crate) fn new() -> Self {
            let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("typic-core-test-{}-{unique}", std::process::id()));
            std::fs::create_dir_all(&path).expect("create test dir");
            Self(path.canonicalize().expect("canonicalize test dir"))
        }

        pub(crate) fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}
