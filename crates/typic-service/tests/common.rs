//! Shared fixtures for the service tests.

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

use typic_core::ToolSettings;
use typic_core::tools::sandbox::{self, SandboxSettings};
use typic_core::tools::{BUILTIN_NAMES, builtin};
use typic_core::{
    CancelToken, CompletionRequest, CompletionResponse, Delta, Limits, PermissionPolicy, Provider,
    ProviderError, StopReason,
};
use typic_protocol::wire::{Request, ServerFrame, SessionEvent};
use typic_providers::EchoProvider;
use typic_service::persistence::JsonlStore;
use typic_service::server::Outbox;
use typic_service::service::{Connection, ServiceError};
use typic_service::{ProviderEntry, Service, ServiceOptions};

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// A scratch directory removed on drop.
pub struct TempDir(PathBuf);

impl Default for TempDir {
    fn default() -> Self {
        Self::new()
    }
}

impl TempDir {
    pub fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "typic-service-test-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(path.join("ws")).unwrap();
        Self(path.canonicalize().unwrap())
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A model that keeps "generating" until it is cancelled.
pub struct SlowProvider;

impl Provider for SlowProvider {
    fn id(&self) -> &str {
        "slow"
    }

    fn complete(
        &self,
        _request: &CompletionRequest<'_>,
        _on_delta: &mut dyn FnMut(Delta<'_>),
        cancel: &CancelToken,
    ) -> Result<CompletionResponse, ProviderError> {
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(20) {
            if cancel.is_cancelled() {
                return Err(ProviderError::Cancelled);
            }
            thread::sleep(Duration::from_millis(10));
        }
        Ok(CompletionResponse {
            content: "finished".into(),
            reasoning: String::new(),
            tool_calls: Vec::new(),
            usage: None,
            stop: StopReason::EndTurn,
        })
    }
}

pub fn build_service(
    root: &Path,
    policy: PermissionPolicy,
    permission_timeout: Duration,
) -> Arc<Service> {
    let mut providers = BTreeMap::new();
    providers.insert(
        "echo".to_owned(),
        ProviderEntry {
            provider: Arc::new(EchoProvider::new("echo")),
            default_model: Some("echo".to_owned()),
            context_window: None,
            max_output_tokens: None,
            input_price: None,
            output_price: None,
        },
    );
    providers.insert(
        "slow".to_owned(),
        ProviderEntry {
            provider: Arc::new(SlowProvider),
            default_model: Some("slow-1".to_owned()),
            context_window: None,
            max_output_tokens: None,
            input_price: None,
            output_price: None,
        },
    );
    let options = ServiceOptions {
        providers,
        default_provider: "echo".to_owned(),
        tools: BUILTIN_NAMES
            .iter()
            .filter_map(|n| builtin(n, &test_tool_settings()))
            .collect(),
        policy,
        limits: Limits::default(),
        default_workspace: root.join("ws"),
        system_prompt: Some("test prompt".to_owned()),
        store: Arc::new(JsonlStore::open(&root.join("data")).unwrap()),
        max_concurrent_turns: 4,
        permission_timeout,
        sandbox_status: "tests".to_owned(),
        undo_root: Some(root.join("undo")),
        skill_folders: Vec::new(),
        hidden_paths: Vec::new(),
        approvals_file: None,
        network: None,
        hooks: typic_service::hooks::HookRunner::default(),
        max_cost_usd: None,
        audit_file: Some(root.join("audit.jsonl")),
        lsp: BTreeMap::new(),
    };
    Arc::new(Service::new(options).unwrap())
}

/// A connection whose outbound frames can be read back in tests.
pub struct TestClient {
    pub conn: Connection,
    pub frames: Receiver<Arc<str>>,
    _peer: UnixStream,
}

impl TestClient {
    pub fn connect(service: &Arc<Service>, capacity: usize) -> Self {
        let (socket, peer) = UnixStream::pair().unwrap();
        let (queue, frames) = mpsc::sync_channel(capacity);
        let conn = Connection::new(
            service.next_connection_id(),
            Arc::new(Outbox::new(
                queue,
                typic_protocol::client::Transport::Unix(socket),
                Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            )),
        );
        Self {
            conn,
            frames,
            _peer: peer,
        }
    }

    /// Next event frame, failing the test on timeout.
    pub fn next_event(&self) -> SessionEvent {
        loop {
            let line = self
                .frames
                .recv_timeout(Duration::from_secs(10))
                .expect("timed out waiting for an event");
            if let ServerFrame::Event { event, .. } = serde_json::from_str(line.trim()).unwrap() {
                return event;
            }
        }
    }

    /// Reads events up to and including the first one matching `stop`.
    pub fn read_until(&self, stop: impl Fn(&SessionEvent) -> bool) -> Vec<SessionEvent> {
        let mut seen = Vec::new();
        loop {
            let event = self.next_event();
            let done = stop(&event);
            seen.push(event);
            if done {
                return seen;
            }
        }
    }

    pub fn read_until_turn_finished(&self) -> Vec<SessionEvent> {
        self.read_until(|e| matches!(e, SessionEvent::TurnFinished { .. }))
    }
}

pub fn call(
    service: &Arc<Service>,
    client: &TestClient,
    request: Request,
) -> Result<Value, ServiceError> {
    service.dispatch(&client.conn, request)
}

pub fn call_ok(service: &Arc<Service>, client: &TestClient, request: Request) -> Value {
    call(service, client, request)
        .unwrap_or_else(|e| panic!("request failed: {} {}", e.code, e.message))
}

pub fn call_err(service: &Arc<Service>, client: &TestClient, request: Request) -> ServiceError {
    match call(service, client, request) {
        Ok(value) => panic!("expected an error, got {value}"),
        Err(error) => error,
    }
}

pub fn create_session(service: &Arc<Service>, client: &TestClient, provider: &str) -> String {
    let result = call_ok(
        service,
        client,
        Request::CreateSession {
            title: None,
            provider: Some(provider.to_owned()),
            model: None,
            workspace: None,
        },
    );
    result["session"]["id"].as_str().unwrap().to_owned()
}

pub fn outcome_of(events: &[SessionEvent]) -> String {
    events
        .iter()
        .rev()
        .find_map(|e| match e {
            SessionEvent::TurnFinished { outcome, .. } => Some(outcome.clone()),
            _ => None,
        })
        .expect("turn did not finish")
}

pub fn text_of(events: &[SessionEvent]) -> String {
    events
        .iter()
        .filter_map(|e| match e {
            SessionEvent::TextDelta { text } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

pub fn wait_until(mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !condition() {
        assert!(Instant::now() < deadline, "condition not met in time");
        thread::sleep(Duration::from_millis(10));
    }
}

/// Tool settings that use a real sandbox when this machine has one, so exec tests exercise it.
pub fn test_tool_settings() -> ToolSettings {
    match sandbox::find_program("bwrap").filter(|p| sandbox::probe(p).is_ok()) {
        Some(program) => ToolSettings {
            sandbox: SandboxSettings {
                program: Some(program),
                ..Default::default()
            },
        },
        None => ToolSettings::default(),
    }
}

/// Whether commands can actually run here. Tests that need command output skip otherwise.
pub fn sandbox_available() -> bool {
    test_tool_settings().sandbox.program.is_some()
}
