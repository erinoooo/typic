//! A read-only research subagent. The runtime intercepts this call so the host can create a
//! child session with its own context and return only the summary.

use serde_json::{Value, json};

use crate::permission::Capability;
use crate::tool::{Tool, ToolContext, ToolError, ToolOutput};

pub struct Task;

impl Tool for Task {
    fn name(&self) -> &str {
        "task"
    }

    fn description(&self) -> &str {
        "Run a read-only research subagent with a fresh context. Use it to explore a codebase, \
         gather facts, or investigate several files without filling this conversation. The \
         child cannot edit files or run commands. Give it a clear, self-contained prompt and a \
         short description."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "description": {"type": "string", "description": "A 3–5 word label for this task."},
                "prompt": {"type": "string", "description": "The complete instruction for the subagent."}
            },
            "required": ["description", "prompt"],
            "additionalProperties": false
        })
    }

    fn capability(&self) -> Capability {
        Capability::FsRead
    }

    fn describe(&self, arguments: &Value) -> String {
        let description = arguments
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("research");
        format!("subagent: {description}")
    }

    fn invoke(&self, ctx: &ToolContext<'_>, args: &Value) -> Result<ToolOutput, ToolError> {
        if ctx.cancel.is_cancelled() {
            return Err(ToolError::Cancelled);
        }
        let prompt = args
            .get("prompt")
            .and_then(Value::as_str)
            .filter(|prompt| !prompt.trim().is_empty())
            .ok_or_else(|| ToolError::InvalidArguments("`prompt` must not be empty".into()))?;
        if prompt.len() > 32 * 1024 {
            return Err(ToolError::Failed("the subagent prompt is too large".into()));
        }
        // The runtime intercepts this tool and calls the host; reaching here means the host
        // does not support subagents.
        Err(ToolError::Failed(
            "this host does not support subagents".into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cancel::CancelToken;
    use crate::test_util::TempDir;

    fn ctx<'a>(workspace: &'a std::path::Path, cancel: &'a CancelToken) -> ToolContext<'a> {
        ToolContext {
            workspace,
            cancel,
            undo: None,
            hidden: &[],
        }
    }

    #[test]
    fn rejects_an_empty_prompt() {
        let dir = TempDir::new();
        let cancel = CancelToken::new();
        let error = Task
            .invoke(
                &ctx(dir.path(), &cancel),
                &json!({"description": "look", "prompt": " "}),
            )
            .unwrap_err();
        assert!(error.to_string().contains("prompt"), "{error}");
    }
}
