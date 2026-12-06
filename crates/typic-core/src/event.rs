//! Observable activity produced while a turn runs.

use crate::message::ModelStats;
use crate::session::PlanStep;

/// How a turn ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnOutcome {
    /// The model answered without requesting further tools.
    Completed,
    /// Cancellation was requested. Partial output of the interrupted response is discarded.
    Cancelled,
    /// The iteration limit was reached while the model was still requesting tools.
    MaxIterations,
    /// Something unrecoverable happened; the message describes it.
    Failed(String),
}

impl TurnOutcome {
    pub fn as_str(&self) -> &'static str {
        match self {
            TurnOutcome::Completed => "completed",
            TurnOutcome::Cancelled => "cancelled",
            TurnOutcome::MaxIterations => "max_iterations",
            TurnOutcome::Failed(_) => "failed",
        }
    }
}

/// Progress reported to the host as it happens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    TextDelta(String),
    ReasoningDelta(String),
    ToolCallStarted {
        call_id: String,
        tool: String,
        arguments: String,
    },
    ToolCallFinished {
        call_id: String,
        tool: String,
        is_error: bool,
        output: String,
    },
    /// Timing and token counts for one model response. Emitted once per response.
    ModelCall(ModelStats),
    /// The agent's task plan changed.
    PlanUpdated(Vec<PlanStep>),
}
