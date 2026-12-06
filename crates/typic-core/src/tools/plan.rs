//! The agent's task plan: a small, visible checklist it keeps up to date.

use serde_json::{Value, json};

use crate::permission::Capability;
use crate::session::{PlanStatus, PlanStep};
use crate::tool::{Tool, ToolContext, ToolError, ToolOutput};

/// Most steps one plan may contain.
const MAX_STEPS: usize = 50;
/// Longest step text.
const MAX_STEP_CHARS: usize = 500;

pub struct UpdatePlan;

impl Tool for UpdatePlan {
    fn name(&self) -> &str {
        "update_plan"
    }

    fn description(&self) -> &str {
        "Replace the task plan with the current list of steps. Keep it short: 3–8 steps. \
         Mark exactly one step in_progress while working on it, and completed when done. \
         Use this for multi-step tasks so the user can see progress."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "steps": {
                    "type": "array",
                    "description": "The full plan, in order.",
                    "maxItems": MAX_STEPS,
                    "items": {
                        "type": "object",
                        "properties": {
                            "step": {"type": "string", "description": "What this step does."},
                            "status": {
                                "type": "string",
                                "enum": ["pending", "in_progress", "completed"],
                                "description": "Current state of the step."
                            }
                        },
                        "required": ["step", "status"],
                        "additionalProperties": false
                    }
                }
            },
            "required": ["steps"],
            "additionalProperties": false
        })
    }

    fn capability(&self) -> Capability {
        Capability::FsRead
    }

    fn describe(&self, arguments: &Value) -> String {
        let count = arguments
            .get("steps")
            .and_then(Value::as_array)
            .map(Vec::len)
            .unwrap_or(0);
        format!("update plan ({count} steps)")
    }

    fn invoke(&self, ctx: &ToolContext<'_>, args: &Value) -> Result<ToolOutput, ToolError> {
        if ctx.cancel.is_cancelled() {
            return Err(ToolError::Cancelled);
        }
        let plan = parse_steps(args)?;
        Ok(ToolOutput::ok(format!(
            "plan updated ({} steps)",
            plan.len()
        )))
    }
}

/// Parses and validates the `update_plan` arguments. Shared with the runtime, which persists
/// the plan through the host and emits the event.
pub fn parse_steps(args: &Value) -> Result<Vec<PlanStep>, ToolError> {
    let Some(steps) = args.get("steps").and_then(Value::as_array) else {
        return Err(ToolError::InvalidArguments(
            "`steps` must be an array".into(),
        ));
    };
    if steps.len() > MAX_STEPS {
        return Err(ToolError::Failed(format!(
            "a plan may have at most {MAX_STEPS} steps"
        )));
    }
    let mut plan = Vec::with_capacity(steps.len());
    let mut in_progress = 0usize;
    for (index, step) in steps.iter().enumerate() {
        let text = step
            .get("step")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .ok_or_else(|| {
                ToolError::InvalidArguments(format!("step {index} has no `step` text"))
            })?;
        if text.chars().count() > MAX_STEP_CHARS {
            return Err(ToolError::Failed(format!(
                "step {index} is longer than {MAX_STEP_CHARS} characters"
            )));
        }
        let status_text = step
            .get("status")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArguments(format!("step {index} has no `status`")))?;
        let status = PlanStatus::parse(status_text).ok_or_else(|| {
            ToolError::InvalidArguments(format!(
                "step {index} has status `{status_text}`; use pending, in_progress or completed"
            ))
        })?;
        if status == PlanStatus::InProgress {
            in_progress += 1;
        }
        plan.push(PlanStep {
            text: text.to_owned(),
            status,
        });
    }
    if in_progress > 1 {
        return Err(ToolError::Failed(
            "only one plan step may be in_progress at a time".into(),
        ));
    }
    Ok(plan)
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
    fn validates_steps_and_statuses() {
        let dir = TempDir::new();
        let cancel = CancelToken::new();
        let ok = UpdatePlan
            .invoke(
                &ctx(dir.path(), &cancel),
                &json!({"steps": [
                    {"step": "read", "status": "completed"},
                    {"step": "edit", "status": "in_progress"}
                ]}),
            )
            .unwrap();
        assert!(ok.content.contains("2 steps"));

        let bad = UpdatePlan
            .invoke(
                &ctx(dir.path(), &cancel),
                &json!({"steps": [{"step": "x", "status": "doing"}]}),
            )
            .unwrap_err();
        assert!(bad.to_string().contains("pending"), "{bad}");
    }

    #[test]
    fn refuses_more_than_one_in_progress_step() {
        let dir = TempDir::new();
        let cancel = CancelToken::new();
        let error = UpdatePlan
            .invoke(
                &ctx(dir.path(), &cancel),
                &json!({"steps": [
                    {"step": "a", "status": "in_progress"},
                    {"step": "b", "status": "in_progress"}
                ]}),
            )
            .unwrap_err();
        assert!(error.to_string().contains("only one"), "{error}");
    }
}
