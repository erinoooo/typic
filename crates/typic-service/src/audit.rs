//! Append-only audit records for tools and approvals.
//!
//! The file is separate from session history: it is a structured record of what was attempted,
//! what was approved, and what happened. It is readable only by the owner.

use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::Value;

pub struct AuditLog {
    path: PathBuf,
    file: Mutex<File>,
}

impl AuditLog {
    pub fn open(path: PathBuf) -> std::io::Result<Self> {
        if let Some(parent) = path.parent() {
            crate::private::ensure_dir(parent)?;
        }
        let mut options = OpenOptions::new();
        options.create(true).append(true).read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(&path)?;
        Ok(Self {
            path,
            file: Mutex::new(file),
        })
    }

    /// Adds one record, with `at_ms` added when the caller did not supply it.
    pub fn record(&self, mut value: Value) {
        if value.get("at_ms").is_none() {
            value["at_ms"] = Value::from(typic_core::ids::now_millis());
        }
        let Ok(mut line) = serde_json::to_string(&value) else {
            return;
        };
        line.push('\n');
        let mut file = self.file.lock().unwrap_or_else(|p| p.into_inner());
        let _ = file.write_all(line.as_bytes());
        let _ = file.flush();
    }

    /// Reads records for one session, newest first.
    pub fn for_session(&self, session_id: &str, limit: usize) -> Vec<Value> {
        let path = self.path.clone();
        let Ok(file) = File::open(path) else {
            return Vec::new();
        };
        let mut records: Vec<Value> = BufReader::new(file)
            .lines()
            .map_while(Result::ok)
            .filter_map(|line| serde_json::from_str::<Value>(&line).ok())
            .filter(|value| value.get("session_id").and_then(Value::as_str) == Some(session_id))
            .collect();
        records.reverse();
        records.truncate(limit);
        records
    }
}

/// A timestamped path for the default log.
pub fn default_path(data_dir: &Path) -> PathBuf {
    data_dir.join("audit.jsonl")
}
