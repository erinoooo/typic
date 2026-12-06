//! Background jobs: start a sandboxed command, then inspect or stop it without blocking the
//! conversation. The runtime intercepts these tools and delegates to the host's job registry.

use serde_json::{Value, json};

use crate::permission::Capability;
use crate::tool::{Tool, ToolContext, ToolError, ToolOutput};

fn unsupported() -> ToolError {
    ToolError::Failed("this host does not support background jobs".into())
}

pub struct ExecBackground;

impl Tool for ExecBackground {
    fn name(&self) -> &str {
        "exec_background"
    }

    fn description(&self) -> &str {
        "Start a shell command in the sandbox and return a job id immediately. Use job_output \
         to read its output, job_kill to stop it, and job_list to see jobs. The command keeps \
         the same workspace and network rules as exec."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "command": {"type": "string", "description": "Shell command line to run."},
                "timeout_secs": {"type": "integer", "minimum": 1, "maximum": 900, "description": "Time limit. Default 900."}
            },
            "required": ["command"],
            "additionalProperties": false
        })
    }

    fn capability(&self) -> Capability {
        Capability::Exec
    }

    fn describe(&self, arguments: &Value) -> String {
        format!(
            "start in background: {}",
            arguments
                .get("command")
                .and_then(Value::as_str)
                .unwrap_or("?")
        )
    }

    fn invoke(&self, _ctx: &ToolContext<'_>, _arguments: &Value) -> Result<ToolOutput, ToolError> {
        Err(unsupported())
    }
}

pub struct JobOutput;

impl Tool for JobOutput {
    fn name(&self) -> &str {
        "job_output"
    }

    fn description(&self) -> &str {
        "Read the status and current output of a background job started with exec_background."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {"id": {"type": "string", "description": "The job id."}},
            "required": ["id"],
            "additionalProperties": false
        })
    }

    fn capability(&self) -> Capability {
        Capability::FsRead
    }

    fn invoke(&self, _ctx: &ToolContext<'_>, _arguments: &Value) -> Result<ToolOutput, ToolError> {
        Err(unsupported())
    }
}

pub struct JobKill;

impl Tool for JobKill {
    fn name(&self) -> &str {
        "job_kill"
    }

    fn description(&self) -> &str {
        "Stop a running background job."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {"id": {"type": "string", "description": "The job id."}},
            "required": ["id"],
            "additionalProperties": false
        })
    }

    fn capability(&self) -> Capability {
        Capability::Exec
    }

    fn invoke(&self, _ctx: &ToolContext<'_>, _arguments: &Value) -> Result<ToolOutput, ToolError> {
        Err(unsupported())
    }
}

pub struct JobList;

impl Tool for JobList {
    fn name(&self) -> &str {
        "job_list"
    }

    fn description(&self) -> &str {
        "List the background jobs started in this chat, with their status."
    }

    fn parameters(&self) -> Value {
        json!({"type": "object", "properties": {}, "additionalProperties": false})
    }

    fn capability(&self) -> Capability {
        Capability::FsRead
    }

    fn invoke(&self, _ctx: &ToolContext<'_>, _arguments: &Value) -> Result<ToolOutput, ToolError> {
        Err(unsupported())
    }
}
