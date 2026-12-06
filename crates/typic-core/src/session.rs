//! Session state: identity, configuration snapshot, and conversation history.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::message::Message;

/// How a session is allowed to act.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentMode {
    /// Read, search, plan, and use tools subject to the normal permission policy.
    #[default]
    Build,
    /// Read-only exploration and planning; write and exec tools are hidden.
    Plan,
    /// Read-only review; the agent reports findings and cannot write.
    Review,
}

impl AgentMode {
    pub const ALL: [AgentMode; 3] = [AgentMode::Build, AgentMode::Plan, AgentMode::Review];

    pub fn as_str(self) -> &'static str {
        match self {
            AgentMode::Build => "build",
            AgentMode::Plan => "plan",
            AgentMode::Review => "review",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|mode| mode.as_str() == text)
    }

    pub fn is_read_only(self) -> bool {
        !matches!(self, AgentMode::Build)
    }
}

/// One step in the plan the agent maintains for a task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanStep {
    pub text: String,
    pub status: PlanStatus,
}

/// Where a plan step is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanStatus {
    #[default]
    Pending,
    InProgress,
    Completed,
}

impl PlanStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            PlanStatus::Pending => "pending",
            PlanStatus::InProgress => "in_progress",
            PlanStatus::Completed => "completed",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "pending" => Some(PlanStatus::Pending),
            "in_progress" => Some(PlanStatus::InProgress),
            "completed" => Some(PlanStatus::Completed),
            _ => None,
        }
    }
}

/// A point a chat can be rewound to: the first message of a turn and the undo-log position it
/// started from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checkpoint {
    pub message_index: usize,
    pub undo_mark: u64,
    pub created_ms: u64,
}

/// Immutable facts about a session, recorded when it is created.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionMeta {
    pub id: String,
    #[serde(default)]
    pub title: Option<String>,
    pub provider: String,
    pub model: String,
    pub created_ms: u64,
    /// The folder that file and command tools are confined to. Fixed for the session's life.
    pub workspace: PathBuf,
    /// Snapshotted at creation so a session keeps its behaviour when configuration changes.
    #[serde(default)]
    pub system_prompt: Option<String>,
    /// The current behaviour mode. Older sessions load as `build`.
    #[serde(default)]
    pub mode: AgentMode,
    /// The plan the agent currently maintains, if any.
    #[serde(default)]
    pub plan: Vec<PlanStep>,
    /// The session this one was forked from, if any.
    #[serde(default)]
    pub parent_id: Option<String>,
    /// Turn boundaries recorded for rewind.
    #[serde(default)]
    pub checkpoints: Vec<Checkpoint>,
    /// Cost of the model calls in this chat, in millionths of a US dollar.
    #[serde(default)]
    pub cost_micros: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Session {
    pub meta: SessionMeta,
    pub messages: Vec<Message>,
}

impl Session {
    pub fn new(meta: SessionMeta) -> Self {
        Self {
            meta,
            messages: Vec::new(),
        }
    }
}
