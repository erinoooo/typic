//! Language-server diagnostics for one file. The runtime delegates to the host, which owns the
//! configured servers and starts one only for the request.

use serde_json::{Value, json};

use crate::permission::Capability;
use crate::tool::{Tool, ToolContext, ToolError, ToolOutput};

pub struct Diagnostics;

impl Tool for Diagnostics {
    fn name(&self) -> &str {
        "diagnostics"
    }

    fn description(&self) -> &str {
        "Ask the project's language server for errors and warnings in one file. Use this after \
         an edit instead of running a whole build when the language is supported."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "File path relative to the workspace."}
            },
            "required": ["path"],
            "additionalProperties": false
        })
    }

    fn capability(&self) -> Capability {
        Capability::FsRead
    }

    fn describe(&self, arguments: &Value) -> String {
        format!(
            "diagnostics for {}",
            arguments.get("path").and_then(Value::as_str).unwrap_or("?")
        )
    }

    fn invoke(&self, _ctx: &ToolContext<'_>, _arguments: &Value) -> Result<ToolOutput, ToolError> {
        Err(ToolError::Failed(
            "this host does not support language-server diagnostics".into(),
        ))
    }
}
