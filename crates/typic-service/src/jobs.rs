//! Background commands for one chat. A job is the sandboxed `exec` tool running on a thread;
//! the model starts it, keeps working, and reads or kills it later. Output is kept in memory
//! and bounded by the exec tool's own limits.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use serde_json::json;
use typic_core::{CancelToken, Tool, ToolContext};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum JobStatus {
    Running,
    Cancelling,
    Completed,
    Failed,
}

impl JobStatus {
    fn as_str(self) -> &'static str {
        match self {
            JobStatus::Running => "running",
            JobStatus::Cancelling => "cancelling",
            JobStatus::Completed => "completed",
            JobStatus::Failed => "failed",
        }
    }
}

#[derive(Debug)]
struct Job {
    command: String,
    status: JobStatus,
    output: String,
    cancel: CancelToken,
    started_ms: u64,
}

/// The jobs started in one chat.
#[derive(Debug, Clone, Default)]
pub struct JobRegistry {
    jobs: Arc<Mutex<BTreeMap<String, Job>>>,
    next: Arc<AtomicU64>,
}

impl JobRegistry {
    pub fn start(
        &self,
        exec: Arc<dyn Tool>,
        command: String,
        timeout_secs: u64,
        workspace: PathBuf,
        hidden: Vec<PathBuf>,
    ) -> String {
        let number = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let id = format!("job-{number}");
        let cancel = CancelToken::new();
        let job = Job {
            command: command.clone(),
            status: JobStatus::Running,
            output: String::new(),
            cancel: cancel.clone(),
            started_ms: typic_core::ids::now_millis(),
        };
        self.jobs
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(id.clone(), job);
        let jobs = Arc::clone(&self.jobs);
        let id_for_thread = id.clone();
        thread::spawn(move || {
            let ctx = ToolContext {
                workspace: &workspace,
                cancel: &cancel,
                undo: None,
                hidden: &hidden,
            };
            let result = exec.invoke(
                &ctx,
                &json!({"command": command, "timeout_secs": timeout_secs}),
            );
            let mut jobs = jobs.lock().unwrap_or_else(|p| p.into_inner());
            let Some(job) = jobs.get_mut(&id_for_thread) else {
                return;
            };
            match result {
                Ok(output) => {
                    job.output = output.content;
                    job.status = if output.is_error {
                        JobStatus::Failed
                    } else {
                        JobStatus::Completed
                    };
                }
                Err(error) => {
                    job.output = error.to_string();
                    job.status = JobStatus::Failed;
                }
            }
        });
        id
    }

    pub fn output(&self, id: &str) -> Option<(String, String)> {
        let jobs = self.jobs.lock().unwrap_or_else(|p| p.into_inner());
        let job = jobs.get(id)?;
        Some((job.status.as_str().to_owned(), job.output.clone()))
    }

    pub fn kill(&self, id: &str) -> bool {
        let mut jobs = self.jobs.lock().unwrap_or_else(|p| p.into_inner());
        let Some(job) = jobs.get_mut(id) else {
            return false;
        };
        if matches!(job.status, JobStatus::Running) {
            job.status = JobStatus::Cancelling;
            job.cancel.cancel();
        }
        true
    }

    pub fn list(&self) -> String {
        let jobs = self.jobs.lock().unwrap_or_else(|p| p.into_inner());
        if jobs.is_empty() {
            return "No background jobs.".to_owned();
        }
        jobs.iter()
            .map(|(id, job)| {
                format!(
                    "{}  {}  {}  {}",
                    id,
                    job.status.as_str(),
                    job.started_ms,
                    job.command
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

impl Drop for JobRegistry {
    fn drop(&mut self) {
        let jobs = self.jobs.lock().unwrap_or_else(|p| p.into_inner());
        for job in jobs.values() {
            job.cancel.cancel();
        }
    }
}
