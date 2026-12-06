//! Lifecycle hooks: user-configured shell commands that run around a turn.
//!
//! Hooks are trusted configuration, not model output. They run with a minimal environment,
//! a bounded timeout and a bounded output capture. Only the global settings file can define
//! them, so a cloned repository cannot install one silently.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::config::HookConfig;

/// The largest stdout or stderr kept from one hook.
const MAX_HOOK_OUTPUT: usize = 64 * 1024;

#[derive(Debug, Clone, Default)]
pub struct HookRunner {
    hooks: BTreeMap<String, Vec<HookConfig>>,
}

impl HookRunner {
    pub fn new(hooks: BTreeMap<String, Vec<HookConfig>>) -> Self {
        Self { hooks }
    }

    pub fn is_empty(&self) -> bool {
        self.hooks.values().all(Vec::is_empty)
    }

    /// Runs every hook for `event`. Returns combined stdout when a hook produced any.
    ///
    /// `pre_tool` hooks are a policy boundary: a non-zero exit blocks the call, with stderr as
    /// the reason. Other events are advisory.
    pub fn run(
        &self,
        event: &str,
        workspace: &std::path::Path,
        payload: &Value,
    ) -> Result<Option<String>, String> {
        let Some(hooks) = self.hooks.get(event) else {
            return Ok(None);
        };
        let mut output = String::new();
        for hook in hooks {
            let (status, stdout, stderr) = run_one(hook, workspace, event, payload)?;
            if !stdout.trim().is_empty() {
                if !output.is_empty() {
                    output.push('\n');
                }
                output.push_str(stdout.trim_end());
            }
            if event == "pre_tool" && !status.success() {
                let reason = stderr.trim();
                return Err(if reason.is_empty() {
                    format!("the `{event}` hook refused this call")
                } else {
                    format!("a `{event}` hook refused this call: {reason}")
                });
            }
        }
        Ok((!output.is_empty()).then_some(output))
    }
}

fn run_one(
    hook: &HookConfig,
    workspace: &std::path::Path,
    event: &str,
    payload: &Value,
) -> Result<(std::process::ExitStatus, String, String), String> {
    let mut command = Command::new("sh");
    command
        .arg("-c")
        .arg(&hook.command)
        .current_dir(workspace)
        .env_clear()
        .env("PATH", "/usr/local/bin:/usr/bin:/bin")
        .env("TYPIC_EVENT", event)
        .env("TYPIC_WORKSPACE", workspace)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(home) = std::env::var_os("HOME") {
        command.env("HOME", home);
    }
    let mut child = command
        .spawn()
        .map_err(|e| format!("cannot start a hook: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(payload.to_string().as_bytes());
    }
    let mut stdout_pipe = child.stdout.take().expect("stdout is piped");
    let mut stderr_pipe = child.stderr.take().expect("stderr is piped");
    let stdout_reader = thread::spawn(move || read_capped(&mut stdout_pipe));
    let stderr_reader = thread::spawn(move || read_capped(&mut stderr_pipe));

    let deadline = Instant::now() + Duration::from_secs(hook.timeout_secs.clamp(1, 300));
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "a `{event}` hook was stopped after {} seconds",
                    hook.timeout_secs
                ));
            }
            Ok(None) => thread::sleep(Duration::from_millis(20)),
            Err(error) => return Err(format!("a `{event}` hook failed: {error}")),
        }
    };
    let stdout = stdout_reader.join().unwrap_or_default();
    let stderr = stderr_reader.join().unwrap_or_default();
    Ok((status, stdout, stderr))
}

fn read_capped(pipe: &mut impl Read) -> String {
    let mut kept = Vec::new();
    let mut buffer = [0u8; 4096];
    loop {
        match pipe.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(read) => {
                if kept.len() < MAX_HOOK_OUTPUT {
                    let room = MAX_HOOK_OUTPUT - kept.len();
                    kept.extend_from_slice(&buffer[..read.min(room)]);
                }
            }
        }
    }
    String::from_utf8_lossy(&kept).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn hook(command: &str) -> HookConfig {
        HookConfig {
            command: command.to_owned(),
            timeout_secs: 5,
        }
    }

    #[test]
    fn a_pre_tool_hook_can_block_with_a_reason() {
        let mut hooks = BTreeMap::new();
        hooks.insert(
            "pre_tool".to_owned(),
            vec![hook("echo not in this repo >&2; exit 2")],
        );
        let runner = HookRunner::new(hooks);
        let error = runner
            .run(
                "pre_tool",
                std::path::Path::new("/tmp"),
                &json!({"tool": "write_file"}),
            )
            .unwrap_err();
        assert!(error.contains("not in this repo"), "{error}");
    }

    #[test]
    fn a_hook_receives_the_payload_on_stdin() {
        let mut hooks = BTreeMap::new();
        hooks.insert("session_start".to_owned(), vec![hook("cat; echo seen >&2")]);
        let runner = HookRunner::new(hooks);
        let output = runner
            .run(
                "session_start",
                std::path::Path::new("/tmp"),
                &json!({"a": 1}),
            )
            .unwrap();
        assert_eq!(output.as_deref(), Some("{\"a\":1}"));
    }
}
