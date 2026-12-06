//! Command execution. Commands run inside the sandbox, after the command policy has checked
//! them. The `exec` capability defaults to `Ask`, so each command still needs approval.

use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::netproxy::{FilterProxy, HostFilter};
use super::sandbox::{self, Network, NetworkSwitch, SandboxSettings};
use super::shell_policy::{self, Verdict};
use super::{home_dir, optional_u64, required_str};
use crate::permission::Capability;
use crate::tool::{Tool, ToolContext, ToolError, ToolOutput, truncate_chars};

const DEFAULT_TIMEOUT_SECS: u64 = 120;
const MAX_TIMEOUT_SECS: u64 = 900;
/// Bytes kept from each output stream. Output beyond this is read and discarded so the
/// child never blocks on a full pipe.
const STREAM_LIMIT: usize = 64 * 1024;
const POLL_INTERVAL: Duration = Duration::from_millis(20);
/// How long to wait for output readers after the command has finished.
const READER_GRACE: Duration = Duration::from_millis(500);

pub struct Exec {
    sandbox: SandboxSettings,
}

impl Exec {
    pub fn new(sandbox: SandboxSettings) -> Self {
        Self { sandbox }
    }
}

impl Tool for Exec {
    fn name(&self) -> &str {
        "exec"
    }

    fn description(&self) -> &str {
        "Run a shell command (`sh -c`) in a sandbox. Only the folder this chat works in is \
         visible and writable; system programs are read-only; the network is off unless the user \
         enabled it. Returns the exit status and captured stdout and stderr. The command is killed \
         if it exceeds timeout_secs or the turn is cancelled."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "command": {"type": "string", "description": "Shell command line to run."},
                "timeout_secs": {"type": "integer", "minimum": 1, "maximum": MAX_TIMEOUT_SECS,
                                 "description": "Time limit in seconds. Default 120."}
            },
            "required": ["command"],
            "additionalProperties": false
        })
    }

    fn capability(&self) -> Capability {
        Capability::Exec
    }

    fn describe(&self, arguments: &Value) -> String {
        let command = arguments
            .get("command")
            .and_then(Value::as_str)
            .unwrap_or("?");
        // The approval must show enough of the command to judge it. The shell policy already
        // caps the whole command at 4096 bytes.
        truncate_chars(command, 4096)
    }

    fn precheck(&self, ctx: &ToolContext<'_>, arguments: &Value) -> Result<(), ToolError> {
        let command = required_str(arguments, "command")?;
        match shell_policy::check(command, ctx.workspace, home_dir().as_deref()) {
            Verdict::Allowed => Ok(()),
            Verdict::Blocked(reason) => Err(ToolError::Blocked(reason)),
        }
    }

    fn invoke(&self, ctx: &ToolContext<'_>, arguments: &Value) -> Result<ToolOutput, ToolError> {
        let command = required_str(arguments, "command")?;
        if command.trim().is_empty() {
            return Err(ToolError::InvalidArguments(
                "`command` must not be empty".into(),
            ));
        }
        // Checked again here: the policy must hold even when a caller skips `precheck`.
        self.precheck(ctx, arguments)?;
        let timeout = Duration::from_secs(
            optional_u64(arguments, "timeout_secs")?
                .unwrap_or(DEFAULT_TIMEOUT_SECS)
                .clamp(1, MAX_TIMEOUT_SECS),
        );
        run_in_sandbox(&self.sandbox, ctx, command, timeout)
    }
}

type Captured = (bool, Vec<u8>, bool);

/// Runs `command` inside the sandbox. Exposed to the crate so tests can confirm that the
/// sandbox holds even when the command policy has been bypassed.
pub(crate) fn run_in_sandbox(
    settings: &SandboxSettings,
    ctx: &ToolContext<'_>,
    command: &str,
    timeout: Duration,
) -> Result<ToolOutput, ToolError> {
    let program = settings.program.as_ref().ok_or_else(|| {
        ToolError::Failed(
            "commands are switched off: bubblewrap is not available on this machine. Install the \
             `bubblewrap` package to let Typic run commands."
                .to_owned(),
        )
    })?;
    // Trusted mode runs the filtering proxy for as long as this command does. It is dropped
    // when this call returns, so the command cannot reach it afterwards.
    // The mode is read now, so a change made while the service runs applies to this command.
    let current = SandboxSettings {
        network: settings
            .live
            .as_ref()
            .map_or_else(|| settings.network.clone(), NetworkSwitch::get),
        live: None,
        ..settings.clone()
    };
    let proxy = match &current.network {
        Network::Trusted { hosts } if current.relay.is_some() => Some(
            FilterProxy::start(HostFilter::new(hosts))
                .map_err(|e| ToolError::Failed(format!("cannot start the network filter: {e}")))?,
        ),
        _ => None,
    };
    let args = sandbox::build_args(
        &current,
        ctx.workspace,
        command,
        proxy.as_ref().map(FilterProxy::dir),
    );

    let mut process = Command::new(program);
    process
        .args(&args)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .current_dir(ctx.workspace)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Make the sandbox a process-group leader so the whole tree can be killed together.
        process.process_group(0);
    }

    let mut child = process
        .spawn()
        .map_err(|e| ToolError::Failed(format!("cannot start the sandbox: {e}")))?;

    let (tx, rx) = mpsc::channel::<Captured>();
    if let Some(stdout) = child.stdout.take() {
        spawn_reader(stdout, false, tx.clone());
    }
    if let Some(stderr) = child.stderr.take() {
        spawn_reader(stderr, true, tx.clone());
    }
    drop(tx);

    let started = Instant::now();
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {}
            Err(e) => {
                kill_tree(&mut child);
                return Err(ToolError::Failed(format!(
                    "waiting for command failed: {e}"
                )));
            }
        }
        if ctx.cancel.is_cancelled() {
            kill_tree(&mut child);
            return Err(ToolError::Cancelled);
        }
        if started.elapsed() >= timeout {
            kill_tree(&mut child);
            timed_out = true;
            break None;
        }
        thread::sleep(POLL_INTERVAL);
    };
    if status.is_some() {
        // Stop anything the command left running in the background.
        kill_tree(&mut child);
    }

    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut truncated = false;
    let deadline = Instant::now() + READER_GRACE;
    while let Ok((is_stderr, bytes, cut)) =
        rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
    {
        truncated |= cut;
        if is_stderr {
            stderr = bytes;
        } else {
            stdout = bytes;
        }
    }

    let mut content = String::new();
    if timed_out {
        content.push_str(&format!(
            "timed out after {}s and was killed\n",
            timeout.as_secs()
        ));
    } else if let Some(status) = status {
        match status.code() {
            Some(code) => content.push_str(&format!("exit status: {code}\n")),
            None => content.push_str("terminated by a signal\n"),
        }
    }
    if stdout.is_empty() && stderr.is_empty() {
        content.push_str("(no output)\n");
    }
    append_stream(&mut content, "stdout", &stdout);
    append_stream(&mut content, "stderr", &stderr);
    if truncated {
        content.push_str("[output truncated]\n");
    }

    // What the network filter allowed and refused while the command ran.
    if let Some(proxy) = &proxy {
        let decisions = proxy.take_log();
        if !decisions.is_empty() {
            content.push_str("network:\n");
            for decision in decisions {
                content.push_str(&format!("  {decision}\n"));
            }
        }
    }

    let succeeded = status.is_some_and(|s| s.success()) && !timed_out;
    Ok(ToolOutput {
        content,
        is_error: !succeeded,
    })
}

fn append_stream(out: &mut String, label: &str, bytes: &[u8]) {
    if bytes.is_empty() {
        return;
    }
    out.push_str(&format!("--- {label} ---\n"));
    out.push_str(&String::from_utf8_lossy(bytes));
    if !out.ends_with('\n') {
        out.push('\n');
    }
}

fn spawn_reader<R>(mut stream: R, is_stderr: bool, tx: mpsc::Sender<Captured>)
where
    R: Read + Send + 'static,
{
    thread::spawn(move || {
        let mut kept = Vec::new();
        let mut truncated = false;
        let mut chunk = [0u8; 8192];
        loop {
            match stream.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(read) => {
                    let room = STREAM_LIMIT - kept.len().min(STREAM_LIMIT);
                    let take = room.min(read);
                    kept.extend_from_slice(&chunk[..take]);
                    truncated |= take < read;
                }
            }
        }
        let _ = tx.send((is_stderr, kept, truncated));
    });
}

/// Kills the child and, on Unix, every process in its group.
fn kill_tree(child: &mut Child) {
    kill_group(child.id());
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(unix)]
fn kill_group(pid: u32) {
    // The child was made a process-group leader when it started, so its pid is the group id.
    // SAFETY: `killpg` only delivers a signal. An invalid or already-empty group makes it
    // return an error, which is deliberately ignored.
    unsafe {
        libc::killpg(pid as libc::pid_t, libc::SIGKILL);
    }
}

#[cfg(not(unix))]
fn kill_group(_pid: u32) {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cancel::CancelToken;
    use crate::test_util::TempDir;

    /// Sandbox settings for a machine where bubblewrap works; `None` skips the test.
    fn sandboxed() -> Option<SandboxSettings> {
        let program = sandbox::find_program("bwrap")?;
        match sandbox::probe(&program) {
            Ok(()) => Some(SandboxSettings {
                program: Some(program),
                ..Default::default()
            }),
            Err(reason) => {
                eprintln!("skipping sandbox test: {reason}");
                None
            }
        }
    }

    fn run(
        dir: &TempDir,
        settings: &SandboxSettings,
        args: Value,
        cancel: &CancelToken,
    ) -> Result<ToolOutput, ToolError> {
        let ctx = ToolContext {
            workspace: dir.path(),
            cancel,
            undo: None,
            hidden: &[],
        };
        Exec::new(settings.clone()).invoke(&ctx, &args)
    }

    #[test]
    fn commands_are_switched_off_without_a_sandbox() {
        let dir = TempDir::new();
        let cancel = CancelToken::new();
        let ctx = ToolContext {
            workspace: dir.path(),
            cancel: &cancel,
            undo: None,
            hidden: &[],
        };
        let result = Exec::new(SandboxSettings::default()).invoke(&ctx, &json!({"command": "ls"}));
        assert!(matches!(result, Err(ToolError::Failed(m)) if m.contains("switched off")));
    }

    #[test]
    fn blocked_commands_are_refused_before_anything_runs() {
        let dir = TempDir::new();
        let cancel = CancelToken::new();
        let result = run(
            &dir,
            &SandboxSettings::default(),
            json!({"command": "sudo rm -rf /"}),
            &cancel,
        );
        assert!(matches!(result, Err(ToolError::Blocked(m)) if m.contains("sudo")));
    }

    #[test]
    fn captures_stdout_and_exit_status() {
        let Some(settings) = sandboxed() else { return };
        let dir = TempDir::new();
        let out = run(
            &dir,
            &settings,
            json!({"command": "echo hello; echo oops >&2"}),
            &CancelToken::new(),
        )
        .unwrap();
        assert!(!out.is_error);
        assert!(out.content.contains("exit status: 0"));
        assert!(out.content.contains("hello"));
        assert!(out.content.contains("oops"));
    }

    #[test]
    fn non_zero_exit_is_reported_as_error() {
        let Some(settings) = sandboxed() else { return };
        let dir = TempDir::new();
        let out = run(
            &dir,
            &settings,
            json!({"command": "exit 3"}),
            &CancelToken::new(),
        )
        .unwrap();
        assert!(out.is_error);
        assert!(out.content.contains("exit status: 3"));
    }

    #[test]
    fn the_folder_is_visible_and_writable() {
        let Some(settings) = sandboxed() else { return };
        let dir = TempDir::new();
        std::fs::write(dir.path().join("marker.txt"), "x").unwrap();
        let out = run(
            &dir,
            &settings,
            json!({"command": "ls && echo made > made.txt && cat made.txt"}),
            &CancelToken::new(),
        )
        .unwrap();
        assert!(out.content.contains("marker.txt"));
        assert!(
            dir.path().join("made.txt").exists(),
            "the folder is writable"
        );
    }

    #[test]
    fn system_locations_are_read_only() {
        let Some(settings) = sandboxed() else { return };
        let dir = TempDir::new();
        let out = run(
            &dir,
            &settings,
            json!({"command": "echo x > /usr/typic-probe-file"}),
            &CancelToken::new(),
        )
        .unwrap();
        assert!(
            out.is_error,
            "writing under /usr must fail: {}",
            out.content
        );
        assert!(!std::path::Path::new("/usr/typic-probe-file").exists());
    }

    #[test]
    fn the_sandbox_holds_even_when_the_policy_is_bypassed() {
        let Some(settings) = sandboxed() else { return };
        let dir = TempDir::new();
        let cancel = CancelToken::new();
        let ctx = ToolContext {
            workspace: dir.path(),
            cancel: &cancel,
            undo: None,
            hidden: &[],
        };
        // Skips `precheck` on purpose: the sandbox alone must refuse these.
        let passwd =
            run_in_sandbox(&settings, &ctx, "cat /etc/passwd", Duration::from_secs(20)).unwrap();
        assert!(passwd.is_error, "{}", passwd.content);
        assert!(!passwd.content.contains("root:"));
        let root = run_in_sandbox(&settings, &ctx, "ls /", Duration::from_secs(20)).unwrap();
        assert!(!root.content.contains("home"), "{}", root.content);
    }

    #[test]
    fn secrets_in_the_environment_do_not_reach_commands() {
        let Some(settings) = sandboxed() else { return };
        let dir = TempDir::new();
        let out = run(
            &dir,
            &settings,
            json!({"command": "env"}),
            &CancelToken::new(),
        )
        .unwrap();
        assert!(out.content.contains("TYPIC_SANDBOX=1"));
        assert!(!out.content.contains("HOME=/home"), "{}", out.content);
    }

    #[test]
    fn times_out_and_kills_the_process_tree() {
        let Some(settings) = sandboxed() else { return };
        let dir = TempDir::new();
        let started = Instant::now();
        let out = run(
            &dir,
            &settings,
            json!({"command": "sleep 30 & sleep 30; echo unreachable", "timeout_secs": 1}),
            &CancelToken::new(),
        )
        .unwrap();
        assert!(out.is_error);
        assert!(out.content.contains("timed out"));
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn cancellation_stops_a_running_command() {
        let Some(settings) = sandboxed() else { return };
        let dir = TempDir::new();
        let cancel = CancelToken::new();
        let canceller = cancel.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(300));
            canceller.cancel();
        });
        let started = Instant::now();
        let result = run(&dir, &settings, json!({"command": "sleep 30"}), &cancel);
        assert_eq!(result, Err(ToolError::Cancelled));
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn files_beside_the_folder_cannot_be_read() {
        let Some(settings) = sandboxed() else { return };
        let root = TempDir::new();
        let workspace = root.path().join("project");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::write(root.path().join("outside.txt"), "outside secret").unwrap();
        let cancel = CancelToken::new();
        let ctx = ToolContext {
            workspace: &workspace,
            cancel: &cancel,
            undo: None,
            hidden: &[],
        };
        let result = run_in_sandbox(
            &settings,
            &ctx,
            "cat ../outside.txt",
            Duration::from_secs(20),
        )
        .unwrap();
        assert!(result.is_error, "{}", result.content);
        assert!(!result.content.contains("outside secret"));
    }

    #[test]
    fn the_network_is_unreachable_even_on_loopback() {
        let Some(settings) = sandboxed() else { return };
        let dir = TempDir::new();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let cancel = CancelToken::new();
        let ctx = ToolContext {
            workspace: dir.path(),
            cancel: &cancel,
            undo: None,
            hidden: &[],
        };
        let command = format!("bash -c 'exec 3<>/dev/tcp/127.0.0.1/{port} && echo connected'");
        let result = run_in_sandbox(&settings, &ctx, &command, Duration::from_secs(20)).unwrap();
        assert!(!result.content.contains("connected"), "{}", result.content);
        assert!(result.is_error, "{}", result.content);
    }

    /// A command that tries to connect to `port` on this machine and reports whether it could.
    fn connect_to(port: u16) -> String {
        format!("bash -c 'exec 3<>/dev/tcp/127.0.0.1/{port} && echo connected'")
    }

    #[test]
    fn full_network_reaches_this_machine() {
        let Some(mut settings) = sandboxed() else {
            return;
        };
        settings.network = Network::Full;
        let dir = TempDir::new();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let cancel = CancelToken::new();
        let ctx = ToolContext {
            workspace: dir.path(),
            cancel: &cancel,
            undo: None,
            hidden: &[],
        };
        let result =
            run_in_sandbox(&settings, &ctx, &connect_to(port), Duration::from_secs(20)).unwrap();
        assert!(result.content.contains("connected"), "{}", result.content);
    }

    #[test]
    fn trusted_mode_without_its_relay_has_no_network_at_all() {
        // Without the relay there is nothing to carry a connection, so the safe answer is no
        // network, never the host's network.
        let Some(mut settings) = sandboxed() else {
            return;
        };
        settings.network = Network::Trusted {
            hosts: vec!["localhost".into()],
        };
        assert!(settings.relay.is_none());
        let dir = TempDir::new();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let cancel = CancelToken::new();
        let ctx = ToolContext {
            workspace: dir.path(),
            cancel: &cancel,
            undo: None,
            hidden: &[],
        };
        let result =
            run_in_sandbox(&settings, &ctx, &connect_to(port), Duration::from_secs(20)).unwrap();
        assert!(!result.content.contains("connected"), "{}", result.content);
    }

    #[test]
    fn rejects_empty_commands() {
        let dir = TempDir::new();
        let result = run(
            &dir,
            &SandboxSettings::default(),
            json!({"command": "   "}),
            &CancelToken::new(),
        );
        assert!(matches!(result, Err(ToolError::InvalidArguments(_))));
    }
}
