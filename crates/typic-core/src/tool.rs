//! The tool abstraction and registry.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::cancel::CancelToken;
use crate::permission::Capability;

/// What a model is told about a tool.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    /// JSON Schema describing the arguments object.
    pub parameters: Value,
}

/// Per-invocation context handed to a tool.
#[derive(Debug, Clone, Copy)]
pub struct ToolContext<'a> {
    /// Canonical absolute path of the folder this chat is confined to.
    pub workspace: &'a Path,
    pub cancel: &'a CancelToken,
    /// Where file changes are recorded so they can be undone. `None` when the host keeps no log.
    pub undo: Option<&'a dyn crate::undo::UndoLog>,
    /// Paths the host keeps private even when they sit inside the workspace: its settings,
    /// keys, session store, socket, and credential folders such as `.ssh`.
    pub hidden: &'a [std::path::PathBuf],
}

/// A successful tool result. `is_error` marks results the model should treat as
/// failures even though the tool itself ran (for example, a non-zero exit code).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolOutput {
    pub content: String,
    pub is_error: bool,
}

impl ToolOutput {
    pub fn ok(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ToolError {
    #[error("invalid arguments: {0}")]
    InvalidArguments(String),
    #[error("{0}")]
    Failed(String),
    /// The call was refused before it could run, and will never run. The reason is shown
    /// to the user and to the model. Blocked calls are never offered for approval.
    #[error("blocked: {0}")]
    Blocked(String),
    #[error("cancelled")]
    Cancelled,
}

/// A capability the model can invoke.
pub trait Tool: Send + Sync {
    fn name(&self) -> &str;
    fn description(&self) -> &str;
    fn parameters(&self) -> Value;

    /// The permission category this tool's actions fall under.
    fn capability(&self) -> Capability;

    /// A one-line, human-readable summary of a pending call, shown to the user when
    /// permission is requested.
    fn describe(&self, arguments: &Value) -> String {
        let rendered = arguments.to_string();
        format!("{}({})", self.name(), truncate_chars(&rendered, 200))
    }

    /// Refuses calls that must never run, before any question is asked. The default
    /// accepts everything.
    fn precheck(&self, _ctx: &ToolContext<'_>, _arguments: &Value) -> Result<(), ToolError> {
        Ok(())
    }

    /// A preview of what the call would do, shown with the approval question. `None` when there
    /// is nothing useful to preview.
    fn preview(&self, _ctx: &ToolContext<'_>, _arguments: &Value) -> Option<String> {
        None
    }

    fn invoke(&self, ctx: &ToolContext<'_>, arguments: &Value) -> Result<ToolOutput, ToolError>;

    /// Builds the spec sent to providers. Called once when the tool is registered.
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name().to_owned(),
            description: self.description().to_owned(),
            parameters: self.parameters(),
        }
    }
}

/// The set of tools available to a runtime.
#[derive(Default, Clone)]
pub struct ToolRegistry {
    tools: BTreeMap<String, Arc<dyn Tool>>,
    specs: Vec<ToolSpec>,
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a tool. Panics on a duplicate name, which is a programming error.
    pub fn register(&mut self, tool: Arc<dyn Tool>) {
        let name = tool.name().to_owned();
        assert!(
            !self.tools.contains_key(&name),
            "tool `{name}` registered twice"
        );
        self.specs.push(tool.spec());
        self.tools.insert(name, tool);
    }

    pub fn get(&self, name: &str) -> Option<&Arc<dyn Tool>> {
        self.tools.get(name)
    }

    pub fn specs(&self) -> &[ToolSpec] {
        &self.specs
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.tools.keys().map(String::as_str)
    }

    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
    }
}

/// Truncates to at most `max` characters, appending an ellipsis when cut.
pub fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max).collect();
    out.push('…');
    out
}
