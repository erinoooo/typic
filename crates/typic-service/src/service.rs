//! The service core: sessions, turns, permissions and event fan-out.
//!
//! Nothing here touches sockets. The server calls [`Service::dispatch`] for each request
//! and passes it a [`Connection`] whose outbox receives events. Tests drive the same
//! entry point directly.
//!
//! Concurrency model: each turn runs on its own thread and owns the session's lock for
//! its duration. Clients are never blocked by a turn: reads that would need the lock fail
//! fast with `busy`, and events are queued without waiting for slow readers.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::thread;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::Value;

use typic_core::ids::{is_valid_session_id, new_session_id, now_millis};
use typic_core::{
    AgentMode, CancelToken, Capability, Event, Host, Limits, Message, PermissionPolicy,
    PermissionRequest, Provider, Runtime, Session, SessionMeta, SessionStore, StoreError, Tool,
    ToolRegistry, TurnOutcome,
};
use typic_protocol::wire::{
    CancelResult, DiffResult, Empty, HelloResult, HistoryResult, Request, RewindResult,
    ServerFrame, SessionEvent, SessionInfo, SessionListResult, SessionResult, StatusResult,
};
use typic_protocol::{PROTOCOL_VERSION, codes};

use crate::convert;
use crate::server::Outbox;

pub const SERVICE_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const MAX_INPUT_BYTES: usize = 64 * 1024;
pub const MAX_TITLE_BYTES: usize = 256;
pub const MAX_MODEL_BYTES: usize = 256;
const HISTORY_DEFAULT_LIMIT: usize = 100;
const HISTORY_MAX_LIMIT: usize = 1000;
/// Soft cap on the bytes one history page may carry, keeping frames well under the limit.
const HISTORY_PAGE_BYTES: usize = 256 * 1024;
/// How often a waiting permission request re-checks for cancellation.
const POLL: Duration = Duration::from_millis(100);

/// A configured model backend and the model used when a session does not name one.
pub struct ProviderEntry {
    pub provider: Arc<dyn Provider>,
    pub default_model: Option<String>,
    /// The model's context window in tokens, when the settings say what it is.
    pub context_window: Option<u64>,
    /// The model's reply limit in tokens, when the settings say what it is.
    pub max_output_tokens: Option<u64>,
    /// Price per million input tokens.
    pub input_price: Option<f64>,
    /// Price per million output tokens.
    pub output_price: Option<f64>,
}

/// Everything needed to construct a [`Service`]. Built from configuration, or by hand in tests.
pub struct ServiceOptions {
    pub providers: BTreeMap<String, ProviderEntry>,
    pub default_provider: String,
    pub tools: Vec<Arc<dyn Tool>>,
    pub policy: PermissionPolicy,
    pub limits: Limits,
    /// Folder used by clients that do not name one when creating a chat.
    pub default_workspace: PathBuf,
    /// Replaces the built-in system prompt for every new chat.
    pub system_prompt: Option<String>,
    pub store: Arc<dyn SessionStore>,
    pub max_concurrent_turns: usize,
    pub permission_timeout: Duration,
    /// Whether commands run in a sandbox, and if not, why not. Shown to clients.
    pub sandbox_status: String,
    /// Where each chat's undo records are kept, in a folder per chat. `None` keeps none, so file
    /// changes cannot be undone.
    pub undo_root: Option<PathBuf>,
    /// Folders, besides each chat's own, where skills are looked for.
    pub skill_folders: Vec<PathBuf>,
    /// Paths that file tools must treat as absent even when they are inside a chat's folder.
    pub hidden_paths: Vec<PathBuf>,
    /// Where "always" approvals are kept between runs. `None` keeps them in memory only.
    pub approvals_file: Option<PathBuf>,
    /// The network mode, which clients may change while the service runs. `None` when commands
    /// are off.
    pub network: Option<typic_core::tools::sandbox::NetworkSwitch>,
    /// Lifecycle hooks from the settings file.
    pub hooks: crate::hooks::HookRunner,
    /// Per-chat cost cap in US dollars.
    pub max_cost_usd: Option<f64>,
    /// Where structured tool/approval records are kept.
    pub audit_file: Option<PathBuf>,
    /// Language servers for diagnostics.
    pub lsp: BTreeMap<String, crate::lsp::LspServerConfig>,
}

/// A failure that becomes an error response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceError {
    pub code: &'static str,
    pub message: String,
}

impl ServiceError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

type Outcome = Result<Value, ServiceError>;

/// One client connection as seen by the service.
pub struct Connection {
    id: u64,
    outbox: Arc<Outbox>,
    subscriptions: Mutex<HashSet<String>>,
}

impl Connection {
    pub fn new(id: u64, outbox: Arc<Outbox>) -> Self {
        Self {
            id,
            outbox,
            subscriptions: Mutex::new(HashSet::new()),
        }
    }

    pub fn id(&self) -> u64 {
        self.id
    }
}

pub struct Service {
    providers: BTreeMap<String, ProviderEntry>,
    default_provider: String,
    default_workspace: PathBuf,
    runtime: Runtime,
    hidden_paths: Vec<PathBuf>,
    hooks: crate::hooks::HookRunner,
    max_cost_usd: Option<f64>,
    audit: Option<crate::audit::AuditLog>,
    lsp: crate::lsp::LspManager,
    store: Arc<dyn SessionStore>,
    system_prompt: Option<String>,
    shutdown_requested: AtomicBool,
    sessions: Mutex<HashMap<String, Arc<SessionEntry>>>,
    active_turns: AtomicUsize,
    max_concurrent_turns: usize,
    permission_timeout: Duration,
    next_connection_id: AtomicU64,
    sandbox_status: String,
    undo_root: Option<PathBuf>,
    approvals: Arc<crate::approvals::Approvals>,
    network: Option<typic_core::tools::sandbox::NetworkSwitch>,
}

impl Service {
    pub fn new(options: ServiceOptions) -> io::Result<Self> {
        if !options.providers.contains_key(&options.default_provider) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "default provider `{}` is not configured",
                    options.default_provider
                ),
            ));
        }
        let mut tools = ToolRegistry::new();
        for tool in options.tools {
            tools.register(tool);
        }
        let hidden_paths = options.hidden_paths;
        let runtime = Runtime::new(tools, options.policy, options.limits)
            .with_skill_folders(options.skill_folders)
            .with_hidden_paths(hidden_paths.clone());
        Ok(Self {
            providers: options.providers,
            default_provider: options.default_provider,
            default_workspace: options.default_workspace,
            runtime,
            hidden_paths,
            hooks: options.hooks,
            max_cost_usd: options.max_cost_usd,
            lsp: crate::lsp::LspManager::new(options.lsp),
            audit: options.audit_file.and_then(|path| {
                crate::audit::AuditLog::open(path)
                    .map_err(|error| eprintln!("typic: cannot open the audit log: {error}"))
                    .ok()
            }),
            store: options.store,
            shutdown_requested: AtomicBool::new(false),
            system_prompt: options.system_prompt,
            sessions: Mutex::new(HashMap::new()),
            active_turns: AtomicUsize::new(0),
            max_concurrent_turns: options.max_concurrent_turns.max(1),
            permission_timeout: options.permission_timeout,
            next_connection_id: AtomicU64::new(1),
            sandbox_status: options.sandbox_status,
            undo_root: options.undo_root,
            approvals: Arc::new(crate::approvals::Approvals::load(options.approvals_file)),
            network: options.network,
        })
    }

    pub fn next_connection_id(&self) -> u64 {
        self.next_connection_id.fetch_add(1, Ordering::Relaxed)
    }

    /// Handles one request. Errors carry a stable code and a message for the client.
    pub fn dispatch(self: &Arc<Self>, conn: &Connection, request: Request) -> Outcome {
        match request {
            Request::Hello {
                protocol_version,
                client: _,
            } => {
                if protocol_version != PROTOCOL_VERSION {
                    return Err(ServiceError::new(
                        codes::VERSION_MISMATCH,
                        format!(
                            "this service speaks protocol {PROTOCOL_VERSION}; the client asked for {protocol_version}"
                        ),
                    ));
                }
                Ok(to_value(&HelloResult {
                    protocol_version: PROTOCOL_VERSION,
                    service_version: SERVICE_VERSION.to_owned(),
                }))
            }
            Request::Status => Ok(to_value(&self.status())),
            Request::ListSessions => self.list_sessions(),
            Request::CreateSession {
                title,
                provider,
                model,
                workspace,
            } => self.create_session(title, provider, model, workspace),
            Request::GetSession { session_id } => {
                let entry = self.entry(&session_id)?;
                Ok(to_value(&SessionResult {
                    session: self.info(&entry),
                }))
            }
            Request::RenameSession { session_id, title } => {
                self.rename_session(&session_id, &title)
            }
            Request::SetSessionModel {
                session_id,
                provider,
                model,
            } => self.set_session_model(&session_id, &provider, &model),
            Request::SetSessionMode { session_id, mode } => {
                self.set_session_mode(&session_id, &mode)
            }
            Request::ForkSession { session_id, title } => {
                self.fork_session(&session_id, title.as_deref())
            }
            Request::RewindSession {
                session_id,
                message_index,
                files,
            } => self.rewind_session(&session_id, message_index, files),
            Request::Diff { session_id } => self.diff(&session_id),
            Request::RedoSession { session_id } => self.redo_session(&session_id),
            Request::CompactSession { session_id } => self.compact_session(&session_id),
            Request::Audit { session_id, limit } => self.audit(&session_id, limit),
            Request::Rules => Ok(to_value(&typic_protocol::wire::RulesResult {
                rules: self
                    .runtime
                    .policy()
                    .rules()
                    .iter()
                    .filter_map(|rule| serde_json::to_value(rule).ok())
                    .collect(),
            })),
            Request::GetHistory {
                session_id,
                offset,
                limit,
            } => self.history(&session_id, offset, limit),
            Request::DeleteSession { session_id } => self.delete_session(&session_id),
            Request::Undo { session_id } => self.undo(&session_id),
            Request::SearchChats { query } => self.search_chats(&query),
            Request::ForgetApprovals { session_id } => self.forget_approvals(&session_id),
            Request::SetNetwork { mode } => self.set_network(&mode),
            Request::Subscribe { session_id } => {
                let entry = self.entry(&session_id)?;
                entry.subscribe(conn.id, Arc::clone(&conn.outbox));
                lock(&conn.subscriptions).insert(session_id);
                Ok(to_value(&SessionResult {
                    session: self.info(&entry),
                }))
            }
            Request::Unsubscribe { session_id } => {
                lock(&conn.subscriptions).remove(&session_id);
                // A deleted session has no cached entry; unsubscribing from it is still a
                // successful no-op rather than a not-found error.
                let entry = lock(&self.sessions).get(&session_id).cloned();
                if let Some(entry) = entry {
                    entry.unsubscribe(conn.id);
                }
                Ok(to_value(&Empty {}))
            }
            Request::SendMessage {
                session_id,
                text,
                attachments,
            } => self.send_message(&session_id, text, attachments),
            Request::Cancel { session_id } => {
                let entry = self.entry(&session_id)?;
                Ok(to_value(&CancelResult {
                    cancelled: entry.cancel_turn(),
                }))
            }
            Request::PermissionReply {
                session_id,
                request_id,
                allow,
                remember,
            } => {
                if !lock(&conn.subscriptions).contains(&session_id) {
                    return Err(ServiceError::new(
                        codes::INVALID_REQUEST,
                        "subscribe to the session before answering its questions",
                    ));
                }
                let entry = self.entry(&session_id)?;
                if entry.answer_permission(request_id, allow, remember) {
                    Ok(to_value(&Empty {}))
                } else {
                    Err(ServiceError::new(
                        codes::NOT_FOUND,
                        format!("no pending permission request {request_id}"),
                    ))
                }
            }
            Request::Shutdown => {
                self.shutdown_requested.store(true, Ordering::Release);
                Ok(to_value(&Empty {}))
            }
        }
    }

    /// Whether a client asked the service to stop. The server acts on this after replying.
    pub fn shutdown_requested(&self) -> bool {
        self.shutdown_requested.load(Ordering::Acquire)
    }

    /// Cancels every active turn, then waits a bounded time for their threads to finish.
    /// Called by the server before exiting, so a provider or command is not simply abandoned.
    pub fn begin_shutdown(&self) {
        for entry in lock(&self.sessions).values() {
            entry.cancel_turn();
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        while self.active_turns.load(Ordering::Acquire) > 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    /// Removes a connection's subscriptions. Called when the client goes away.
    pub fn disconnect(&self, conn: &Connection) {
        let subscribed: Vec<String> = lock(&conn.subscriptions).drain().collect();
        let sessions = lock(&self.sessions);
        for id in subscribed {
            if let Some(entry) = sessions.get(&id) {
                entry.unsubscribe(conn.id);
            }
        }
    }

    /// A chat as clients see it, including the context window of its model's provider.
    fn info_for(&self, meta: &SessionMeta, busy: bool) -> SessionInfo {
        let provider = self.providers.get(&meta.provider);
        convert::session_info(
            meta,
            busy,
            provider.and_then(|p| p.context_window),
            provider.and_then(|p| p.input_price),
            provider.and_then(|p| p.output_price),
            self.max_cost_usd,
        )
    }

    /// A loaded session's info, using the title it may have acquired during this run. The
    /// metadata on disk is updated at the same time, but the in-memory copy is what clients see.
    fn info(&self, entry: &SessionEntry) -> SessionInfo {
        let mut info = self.info_for(&entry.meta(), entry.turn_active());
        info.title = entry.title();
        info
    }

    fn status(&self) -> StatusResult {
        StatusResult {
            service_version: SERVICE_VERSION.to_owned(),
            protocol_version: PROTOCOL_VERSION,
            active_turns: self.active_turns.load(Ordering::Relaxed),
            max_concurrent_turns: self.max_concurrent_turns,
            default_provider: self.default_provider.clone(),
            providers: self.providers.keys().cloned().collect(),
            tools: self.runtime.tools().names().map(str::to_owned).collect(),
            sandbox: self.sandbox_text(),
        }
    }

    /// Returns the session, loading it from storage on first use.
    fn entry(&self, session_id: &str) -> Result<Arc<SessionEntry>, ServiceError> {
        if !is_valid_session_id(session_id) {
            return Err(ServiceError::new(
                codes::INVALID_REQUEST,
                "invalid session id",
            ));
        }
        {
            let sessions = lock(&self.sessions);
            if let Some(entry) = sessions.get(session_id) {
                return Ok(Arc::clone(entry));
            }
        }
        // Load outside the map lock: a slow disk or a large history must not stall every
        // other session operation. If another request loaded the same session meanwhile,
        // use its entry and discard this copy.
        let session = self.store.load(session_id).map_err(store_error)?;
        // A session file is user data, but the service must not act on a workspace that could
        // have come from a hand-edited or imported file. New chats always store an absolute,
        // canonical folder that is not the root of the disk.
        let workspace = &session.meta.workspace;
        if !workspace.is_absolute() || workspace.parent().is_none() {
            return Err(ServiceError::new(
                codes::INTERNAL,
                format!("session `{session_id}` names an unusable folder"),
            ));
        }
        let runtime = self.runtime_for(workspace);
        let candidate = Arc::new(SessionEntry::new(
            session,
            Arc::clone(&self.approvals),
            runtime,
        ));
        let mut sessions = lock(&self.sessions);
        if let Some(existing) = sessions.get(session_id) {
            return Ok(Arc::clone(existing));
        }
        sessions.insert(session_id.to_owned(), Arc::clone(&candidate));
        trim_sessions(&mut sessions, session_id);
        Ok(candidate)
    }

    /// Scans every chat's messages for `query`. At most [`MAX_SEARCH_HITS`] chats are returned,
    /// newest first.
    fn search_chats(&self, query: &str) -> Outcome {
        let needle = query.trim().to_lowercase();
        let mut hits = Vec::new();
        if needle.is_empty() {
            return Ok(to_value(&typic_protocol::wire::SearchResult { hits }));
        }
        for meta in self
            .store
            .list()
            .map_err(store_error)?
            .into_iter()
            .take(MAX_SEARCH_SESSIONS)
        {
            if hits.len() >= MAX_SEARCH_HITS {
                break;
            }
            let Ok(session) = self.store.load(&meta.id) else {
                continue;
            };
            let found = session.messages.iter().find_map(|message| {
                let text = match message {
                    Message::User { content, .. }
                    | Message::Assistant { content, .. }
                    | Message::Tool { content, .. } => content,
                    Message::System { .. } => return None,
                };
                // Lowercasing can change byte lengths (`İ` becomes two code points), so a
                // match position in the folded text is not necessarily a valid byte index in
                // the original. Map it back before slicing.
                let folded = text.to_lowercase();
                let at = folded.find(&needle)?;
                let original = original_offset(text, at);
                let end = original_offset(text, at + needle.len()).min(text.len());
                Some(snippet(text, original, end.saturating_sub(original)))
            });
            if let Some(snippet) = found {
                hits.push(typic_protocol::wire::SearchHit {
                    session_id: meta.id.clone(),
                    title: meta.title.clone(),
                    workspace: meta.workspace.display().to_string(),
                    snippet,
                });
            }
        }
        Ok(to_value(&typic_protocol::wire::SearchResult { hits }))
    }

    fn list_sessions(&self) -> Outcome {
        let mut metas = self.store.list().map_err(store_error)?;
        // Older sessions may have lost their header title to the stale-metadata bug. Recover
        // it from the first user message once, so existing chats reappear in /resume.
        for meta in metas.iter_mut().take(MAX_LISTED_SESSIONS) {
            if meta.title.as_deref().is_some_and(|title| !title.is_empty()) {
                continue;
            }
            let Ok(session) = self.store.load(&meta.id) else {
                continue;
            };
            let Some(first) = session.messages.iter().find_map(|message| match message {
                Message::User { content, .. } if !content.trim().is_empty() => Some(content),
                _ => None,
            }) else {
                continue;
            };
            let title = title_from(first);
            if self.store.set_title(&meta.id, &title).is_ok() {
                meta.title = Some(title);
            }
        }
        let loaded = lock(&self.sessions);
        for meta in &metas {
            if let Some(title) = &meta.title {
                if let Some(entry) = loaded.get(&meta.id) {
                    entry.remember_title(title.clone());
                    lock(&entry.meta).title = Some(title.clone());
                }
            }
        }
        let mut sessions = Vec::new();
        let mut bytes = 0usize;
        for meta in metas.iter().take(MAX_LISTED_SESSIONS) {
            // A session gets a title from its first user message. Until then it is a
            // placeholder created by a client that may never be used; keep it out of every
            // chat picker and out of `typic -c`.
            if meta.title.as_deref().is_none_or(str::is_empty) {
                continue;
            }
            let busy = loaded.get(&meta.id).is_some_and(|e| e.turn_active());
            let info = self.info_for(meta, busy);
            let size = info.workspace.len()
                + info.provider.len()
                + info.model.len()
                + info.title.as_ref().map_or(0, String::len)
                + 128;
            // Keep one oversized entry so a client can still see a very long path, but stop
            // before a list of many long paths can exceed the frame limit.
            if !sessions.is_empty() && bytes.saturating_add(size) > MAX_LIST_BYTES {
                break;
            }
            bytes = bytes.saturating_add(size);
            sessions.push(info);
        }
        Ok(to_value(&SessionListResult { sessions }))
    }

    /// A runtime carrying this folder's project policy and limits, if it has any.
    fn runtime_for(&self, workspace: &Path) -> Runtime {
        let project = crate::project::load(workspace);
        let policy = crate::project::merge_policy(self.runtime.policy(), &project);
        let limits = crate::project::merge_limits(self.runtime.limits(), &project);
        self.runtime.with_policy(policy).with_limits(limits)
    }

    fn create_session(
        &self,
        title: Option<String>,
        provider: Option<String>,
        model: Option<String>,
        workspace: Option<String>,
    ) -> Outcome {
        if title.as_deref().is_some_and(|t| t.len() > MAX_TITLE_BYTES) {
            return Err(ServiceError::new(
                codes::INVALID_REQUEST,
                format!("title exceeds {MAX_TITLE_BYTES} bytes"),
            ));
        }
        let provider_name = provider.unwrap_or_else(|| self.default_provider.clone());
        let configured = self.providers.get(&provider_name).ok_or_else(|| {
            ServiceError::new(
                codes::UNKNOWN_PROVIDER,
                format!("provider `{provider_name}` is not configured"),
            )
        })?;
        let model = match model.or_else(|| configured.default_model.clone()) {
            Some(model) => model,
            None => {
                return Err(ServiceError::new(
                    codes::INVALID_REQUEST,
                    "no model given and the provider has no default_model",
                ));
            }
        };
        if model.trim().is_empty() || model.len() > MAX_MODEL_BYTES {
            return Err(ServiceError::new(
                codes::INVALID_REQUEST,
                format!("model must be 1 to {MAX_MODEL_BYTES} bytes"),
            ));
        }

        let folder = resolve_folder(workspace.as_deref(), &self.default_workspace)?;
        let system_prompt = self
            .system_prompt
            .clone()
            .unwrap_or_else(|| default_system_prompt(&folder));

        let runtime = self.runtime_for(&folder);
        let meta = SessionMeta {
            id: new_session_id(),
            title,
            provider: provider_name,
            model,
            created_ms: now_millis(),
            workspace: folder,
            system_prompt: Some(system_prompt),
            mode: AgentMode::Build,
            plan: Vec::new(),
            parent_id: None,
            checkpoints: Vec::new(),
            cost_micros: 0,
        };
        self.store.create(&meta).map_err(store_error)?;
        if let Err(error) = self.hooks.run(
            "session_start",
            &meta.workspace,
            &serde_json::json!({
                "session_id": meta.id,
                "provider": meta.provider,
                "model": meta.model,
                "workspace": meta.workspace,
            }),
        ) {
            eprintln!("typic: session_start hook failed: {error}");
        }
        let info = self.info_for(&meta, false);
        let id = meta.id.clone();
        let entry = Arc::new(SessionEntry::new(
            Session::new(meta),
            Arc::clone(&self.approvals),
            runtime,
        ));
        let mut sessions = lock(&self.sessions);
        sessions.insert(id.clone(), entry);
        trim_sessions(&mut sessions, &id);
        Ok(to_value(&SessionResult { session: info }))
    }

    /// Expands `@path` mentions into bounded file contents appended to the message.
    fn expand_mentions(&self, workspace: &Path, text: &str) -> String {
        let mut seen = std::collections::HashSet::new();
        let mut out = String::new();
        let mut total = 0usize;
        for token in text.split_whitespace() {
            let Some(raw) = token.strip_prefix('@') else {
                continue;
            };
            let raw = raw.trim_end_matches([',', '.', ':', ';', ')', ']', '}']);
            if raw.is_empty() || !seen.insert(raw.to_owned()) {
                continue;
            }
            if out.len() > 10 {
                break;
            }
            let path = workspace.join(raw);
            let Ok(path) = path.canonicalize() else {
                continue;
            };
            if !path.starts_with(workspace)
                || typic_core::tools::is_hidden(&path, &self.hidden_paths)
                || typic_core::tools::is_sensitive(&path)
                || !path.is_file()
            {
                continue;
            }
            let Ok(metadata) = std::fs::metadata(&path) else {
                continue;
            };
            if metadata.len() > 64 * 1024 || total >= 256 * 1024 {
                continue;
            }
            let Ok(bytes) = std::fs::read(&path) else {
                continue;
            };
            if bytes.contains(&0) {
                continue;
            }
            let Ok(body) = String::from_utf8(bytes) else {
                continue;
            };
            total += body.len();
            out.push_str(&format!("\n\n[file: {raw}]\n```\n{body}\n```"));
        }
        if out.is_empty() {
            text.to_owned()
        } else {
            format!("{text}{out}")
        }
    }

    /// Renames a chat and tells every client. Renaming is safe while a turn runs.
    fn rename_session(&self, session_id: &str, title: &str) -> Outcome {
        let title = title.trim();
        if title.is_empty() || title.len() > MAX_TITLE_BYTES {
            return Err(ServiceError::new(
                codes::INVALID_REQUEST,
                format!("title must be 1 to {MAX_TITLE_BYTES} bytes"),
            ));
        }
        let entry = self.entry(session_id)?;
        self.store
            .set_title(session_id, title)
            .map_err(store_error)?;
        let snapshot = {
            let mut meta = lock(&entry.meta);
            meta.title = Some(title.to_owned());
            meta.clone()
        };
        self.store.update_meta(&snapshot).map_err(store_error)?;
        entry.remember_title(title.to_owned());
        entry.broadcast(SessionEvent::SessionRenamed {
            title: title.to_owned(),
        });
        Ok(to_value(&SessionResult {
            session: self.info(&entry),
        }))
    }

    /// Changes the model used by a chat without touching its history.
    fn set_session_model(&self, session_id: &str, provider: &str, model: &str) -> Outcome {
        let entry = self.entry(session_id)?;
        if entry.turn_active() {
            return Err(ServiceError::new(
                codes::BUSY,
                "wait for the turn to finish before changing the model",
            ));
        }
        if !self.providers.contains_key(provider) {
            return Err(ServiceError::new(
                codes::UNKNOWN_PROVIDER,
                format!("provider `{provider}` is not configured"),
            ));
        }
        if model.trim().is_empty() || model.len() > MAX_MODEL_BYTES {
            return Err(ServiceError::new(
                codes::INVALID_REQUEST,
                format!("model must be 1 to {MAX_MODEL_BYTES} bytes"),
            ));
        }
        let snapshot = {
            let mut meta = lock(&entry.meta);
            meta.provider = provider.to_owned();
            meta.model = model.to_owned();
            meta.clone()
        };
        self.store.update_meta(&snapshot).map_err(store_error)?;
        entry.broadcast(SessionEvent::ModelChanged {
            provider: provider.to_owned(),
            model: model.to_owned(),
        });
        Ok(to_value(&SessionResult {
            session: self.info(&entry),
        }))
    }

    /// Changes a chat's mode: build, plan or review.
    fn set_session_mode(&self, session_id: &str, mode: &str) -> Outcome {
        let entry = self.entry(session_id)?;
        if entry.turn_active() {
            return Err(ServiceError::new(
                codes::BUSY,
                "wait for the turn to finish before changing the mode",
            ));
        }
        let mode = AgentMode::parse(mode).ok_or_else(|| {
            ServiceError::new(codes::INVALID_REQUEST, "mode must be build, plan or review")
        })?;
        let snapshot = {
            let mut meta = lock(&entry.meta);
            meta.mode = mode;
            meta.clone()
        };
        self.store.update_meta(&snapshot).map_err(store_error)?;
        entry.broadcast(SessionEvent::ModeChanged {
            mode: mode.as_str().to_owned(),
        });
        Ok(to_value(&SessionResult {
            session: self.info(&entry),
        }))
    }

    /// Copies a chat's messages into a new session. The fork keeps the same workspace, provider
    /// and model, and records its parent.
    fn fork_session(&self, session_id: &str, title: Option<&str>) -> Outcome {
        let entry = self.entry(session_id)?;
        let messages = entry.lock_session().messages.clone();
        let parent = entry.meta();
        let id = new_session_id();
        let meta = SessionMeta {
            id: id.clone(),
            title: Some(title.map(str::to_owned).unwrap_or_else(|| {
                format!("fork of {}", parent.title.as_deref().unwrap_or(&parent.id))
            })),
            provider: parent.provider.clone(),
            model: parent.model.clone(),
            created_ms: now_millis(),
            workspace: parent.workspace.clone(),
            system_prompt: parent.system_prompt.clone(),
            mode: parent.mode,
            plan: parent.plan.clone(),
            parent_id: Some(parent.id.clone()),
            checkpoints: Vec::new(),
            cost_micros: 0,
        };
        self.store.create(&meta).map_err(store_error)?;
        for message in &messages {
            self.store.append(&id, message).map_err(store_error)?;
        }
        let mut session = Session::new(meta.clone());
        session.messages = messages.clone();
        let child = Arc::new(SessionEntry::new(
            session,
            Arc::clone(&self.approvals),
            entry.runtime.clone(),
        ));
        {
            let mut sessions = lock(&self.sessions);
            sessions.insert(id.clone(), child);
            trim_sessions(&mut sessions, &parent.id);
        }
        Ok(to_value(&SessionResult {
            session: self.info_for(&meta, false),
        }))
    }

    /// Takes a chat back to a turn boundary, optionally restoring files changed since then.
    fn rewind_session(
        &self,
        session_id: &str,
        message_index: Option<usize>,
        files: bool,
    ) -> Outcome {
        let entry = self.entry(session_id)?;
        if entry.turn_active() {
            return Err(ServiceError::new(
                codes::BUSY,
                "wait for the turn to finish before rewinding",
            ));
        }
        let mut session = entry.lock_session();
        let mut meta = entry.meta();
        let checkpoint = match message_index {
            Some(index) => meta
                .checkpoints
                .iter()
                .filter(|point| point.message_index <= index)
                .max_by_key(|point| point.message_index)
                .cloned(),
            None => meta.checkpoints.last().cloned(),
        }
        .ok_or_else(|| {
            ServiceError::new(
                codes::INVALID_REQUEST,
                "there is no earlier turn to rewind to",
            )
        })?;
        if checkpoint.message_index > session.messages.len() {
            return Err(ServiceError::new(
                codes::INVALID_REQUEST,
                "the rewind point is beyond this chat's history",
            ));
        }
        let removed_messages = session.messages[checkpoint.message_index..].to_vec();
        let removed_checkpoints: Vec<typic_core::Checkpoint> = meta
            .checkpoints
            .iter()
            .filter(|point| point.message_index >= checkpoint.message_index)
            .cloned()
            .collect();
        let old_plan = meta.plan.clone();
        let old_cost = meta.cost_micros;
        let mut restored = Vec::new();
        let mut redo_files = Vec::new();
        if files {
            if let Some(root) = &self.undo_root {
                let dir = root.join(&meta.id);
                let log = crate::undo::FileUndoLog::open(dir.clone());
                redo_files = log.capture_since(checkpoint.undo_mark).map_err(|error| {
                    ServiceError::new(
                        codes::INTERNAL,
                        format!("could not capture files for redo: {error}"),
                    )
                })?;
                restored = log
                    .undo_since_within(checkpoint.undo_mark, Some(&meta.workspace))
                    .map_err(|error| {
                        ServiceError::new(
                            codes::INTERNAL,
                            format!("could not restore files: {error}"),
                        )
                    })?;
            }
        }
        if let Some(root) = &self.undo_root {
            crate::undo::RedoLog::open(root.join(&meta.id))
                .save(&crate::undo::RedoState {
                    messages: removed_messages,
                    files: redo_files,
                    checkpoints: removed_checkpoints,
                    plan: old_plan,
                    cost_micros: old_cost,
                })
                .map_err(|error| ServiceError::new(codes::INTERNAL, error))?;
        }
        session.messages.truncate(checkpoint.message_index);
        self.store
            .truncate(&meta.id, checkpoint.message_index)
            .map_err(store_error)?;
        meta.checkpoints
            .retain(|point| point.message_index < checkpoint.message_index);
        meta.plan.clear();
        meta.cost_micros = self.cost_for(&meta.provider, &session.messages);
        session.meta = meta.clone();
        self.store.update_meta(&meta).map_err(store_error)?;
        *lock(&entry.meta) = meta;
        let files: Vec<String> = restored
            .iter()
            .map(|path| {
                path.strip_prefix(&session.meta.workspace)
                    .unwrap_or(path)
                    .display()
                    .to_string()
            })
            .collect();
        entry.broadcast(SessionEvent::RevertCommitted {
            to_message: checkpoint.message_index,
            files: files.clone(),
        });
        Ok(to_value(&RewindResult {
            to_message: checkpoint.message_index,
            files,
        }))
    }

    /// Restores the messages and files removed by the last rewind.
    fn redo_session(&self, session_id: &str) -> Outcome {
        let entry = self.entry(session_id)?;
        if entry.turn_active() {
            return Err(ServiceError::new(
                codes::BUSY,
                "wait for the turn to finish before redoing",
            ));
        }
        let Some(root) = &self.undo_root else {
            return Err(ServiceError::new(
                codes::INVALID_REQUEST,
                "redo is not available in this service",
            ));
        };
        let log = crate::undo::RedoLog::open(root.join(&entry.meta().id));
        let Some(state) = log.load() else {
            return Err(ServiceError::new(
                codes::INVALID_REQUEST,
                "there is nothing to redo",
            ));
        };
        let mut session = entry.lock_session();
        let mut meta = entry.meta();
        crate::undo::FileUndoLog::restore(&state.files, &meta.workspace)
            .map_err(|error| ServiceError::new(codes::INTERNAL, error))?;
        let count = state.messages.len();
        for message in &state.messages {
            session.messages.push(message.clone());
            self.store.append(&meta.id, message).map_err(store_error)?;
        }
        meta.checkpoints.extend(state.checkpoints);
        meta.plan = state.plan;
        meta.cost_micros = state.cost_micros;
        session.meta = meta.clone();
        self.store.update_meta(&meta).map_err(store_error)?;
        *lock(&entry.meta) = meta;
        log.clear();
        let files: Vec<String> = state
            .files
            .iter()
            .map(|file| {
                file.path
                    .strip_prefix(&session.meta.workspace)
                    .unwrap_or(&file.path)
                    .display()
                    .to_string()
            })
            .collect();
        entry.broadcast(SessionEvent::RedoCommitted {
            restored_messages: count,
            files: files.clone(),
        });
        Ok(to_value(&typic_protocol::wire::RedoResult {
            restored_messages: count,
            files,
        }))
    }

    /// The cost of the given messages at a provider's saved prices, in millionths of a dollar.
    fn cost_for(&self, provider: &str, messages: &[Message]) -> u64 {
        let Some(provider) = self.providers.get(provider) else {
            return 0;
        };
        let (input, output) = (provider.input_price, provider.output_price);
        if input.is_none() && output.is_none() {
            return 0;
        }
        let mut micros = 0f64;
        for message in messages {
            let Message::Assistant {
                stats: Some(stats), ..
            } = message
            else {
                continue;
            };
            micros += stats.input_tokens as f64 * input.unwrap_or(0.0)
                + stats.output_tokens as f64 * output.unwrap_or(0.0);
        }
        micros.max(0.0).round() as u64
    }

    /// Returns the chat's audit records.
    fn audit(&self, session_id: &str, limit: Option<usize>) -> Outcome {
        self.entry(session_id)?;
        let records = self
            .audit
            .as_ref()
            .map(|audit| audit.for_session(session_id, limit.unwrap_or(100).min(1000)))
            .unwrap_or_default();
        Ok(to_value(&typic_protocol::wire::AuditResult { records }))
    }

    /// Forces a summary of the conversation now.
    fn compact_session(&self, session_id: &str) -> Outcome {
        let entry = self.entry(session_id)?;
        if entry.turn_active() {
            return Err(ServiceError::new(
                codes::BUSY,
                "wait for the turn to finish before compacting",
            ));
        }
        let meta = entry.meta();
        let Some(configured) = self.providers.get(&meta.provider) else {
            return Err(ServiceError::new(
                codes::UNKNOWN_PROVIDER,
                "the chat's provider is no longer configured",
            ));
        };
        let mut session = entry.lock_session();
        let host = ServiceHost {
            service: self,
            entry: entry.as_ref(),
            depth: 0,
            undo: None,
        };
        entry.runtime.compact_now(
            &mut session,
            configured.provider.as_ref(),
            &meta.model,
            &host,
            &CancelToken::new(),
        );
        Ok(to_value(&Empty {}))
    }

    /// The working tree's diff, for `/diff`. Read-only and bounded.
    fn diff(&self, session_id: &str) -> Outcome {
        let entry = self.entry(session_id)?;
        let workspace = entry.meta().workspace;
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(&workspace)
            .args(["diff", "--no-color", "HEAD", "--"])
            .output();
        let Ok(output) = output else {
            return Ok(to_value(&DiffResult {
                diff: "Git is not available on this computer.".to_owned(),
                unavailable: true,
            }));
        };
        if !output.status.success() {
            let reason = String::from_utf8_lossy(&output.stderr);
            return Ok(to_value(&DiffResult {
                diff: format!(
                    "This folder is not a Git repository, or has no commits yet.\n{}",
                    reason.trim()
                ),
                unavailable: true,
            }));
        }
        let mut diff = String::from_utf8_lossy(&output.stdout).into_owned();
        if diff.len() > 256 * 1024 {
            let mut cut = 256 * 1024;
            while !diff.is_char_boundary(cut) {
                cut -= 1;
            }
            diff.truncate(cut);
            diff.push_str("\n[diff truncated]\n");
        }
        if diff.trim().is_empty() {
            diff = "No uncommitted changes.".to_owned();
        }
        Ok(to_value(&DiffResult {
            diff,
            unavailable: false,
        }))
    }

    /// Creates a read-only child session, runs one prompt, and returns its final text.
    fn spawn_child(
        &self,
        parent: &SessionEntry,
        description: &str,
        prompt: &str,
        depth: usize,
    ) -> Result<String, String> {
        let parent_meta = parent.meta();
        let id = new_session_id();
        let meta = SessionMeta {
            id: id.clone(),
            title: Some(format!(
                "subagent: {}",
                description.chars().take(60).collect::<String>()
            )),
            provider: parent_meta.provider.clone(),
            model: parent_meta.model.clone(),
            created_ms: now_millis(),
            workspace: parent_meta.workspace.clone(),
            system_prompt: Some(
                "You are a read-only research subagent. Inspect files with read, list, grep and \
                 glob. Do not ask to edit files or run commands. Return a concise summary with \
                 file and line references; the parent assistant will use it."
                    .to_owned(),
            ),
            mode: AgentMode::Review,
            plan: Vec::new(),
            parent_id: Some(parent_meta.id.clone()),
            checkpoints: Vec::new(),
            cost_micros: 0,
        };
        self.store.create(&meta).map_err(|e| e.to_string())?;
        let parent_id = parent_meta.id.clone();
        let child = Arc::new(SessionEntry::new(
            Session::new(meta),
            Arc::clone(&self.approvals),
            parent.runtime.clone(),
        ));
        {
            let mut sessions = lock(&self.sessions);
            sessions.insert(id.clone(), Arc::clone(&child));
            trim_sessions(&mut sessions, &parent_id);
        }
        let outcome = self.execute_turn_at(&child, prompt, Vec::new(), &CancelToken::new(), depth);
        let text = child
            .lock_session()
            .messages
            .iter()
            .rev()
            .find_map(|message| match message {
                Message::Assistant { content, .. } if !content.trim().is_empty() => {
                    Some(content.clone())
                }
                _ => None,
            })
            .unwrap_or_else(|| "(the subagent returned no text)".to_owned());
        match outcome {
            TurnOutcome::Completed => {
                Ok(format!("Subagent result (session {id}):\n{}", text.trim()))
            }
            TurnOutcome::Cancelled => Err("the subagent was cancelled".to_owned()),
            TurnOutcome::MaxIterations => Ok(format!(
                "Subagent result (session {id}, hit its step limit):\n{}",
                text.trim()
            )),
            TurnOutcome::Failed(error) => Err(format!("the subagent failed: {error}")),
        }
    }

    fn history(&self, session_id: &str, offset: usize, limit: Option<usize>) -> Outcome {
        let entry = self.entry(session_id)?;
        // A running turn holds the session. Its messages as they stood when it began are kept
        // aside, so a client opening the chat mid-turn still sees everything before it; the
        // turn itself arrives as events.
        let held;
        let snapshot;
        let all: &[typic_core::Message] = match entry.session.try_lock() {
            Ok(guard) => {
                held = guard;
                &held.messages
            }
            Err(TryLockError::WouldBlock) => match lock(&entry.before_turn).clone() {
                Some(messages) => {
                    snapshot = messages;
                    &snapshot
                }
                None => {
                    return Err(ServiceError::new(
                        codes::BUSY,
                        "the session is busy; retry when the turn finishes",
                    ));
                }
            },
            Err(TryLockError::Poisoned(poisoned)) => {
                held = poisoned.into_inner();
                &held.messages
            }
        };

        let total = all.len();
        let limit = limit
            .unwrap_or(HISTORY_DEFAULT_LIMIT)
            .clamp(1, HISTORY_MAX_LIMIT);
        let mut messages = Vec::new();
        let mut bytes = 0usize;
        let mut index = offset;
        while index < total && messages.len() < limit {
            let message = &all[index];
            let mut size = message.approx_bytes();
            if let Message::Assistant { reasoning, .. } = message {
                // Reasoning is not sent back to a provider, but it is part of the history
                // frame and must count against the page budget.
                size = size.saturating_add(reasoning.len());
            }
            let size = size.min(convert::HISTORY_FIELD_BYTES * 4);
            if !messages.is_empty() && bytes + size > HISTORY_PAGE_BYTES {
                break;
            }
            bytes += size;
            messages.push(convert::message(message));
            index += 1;
        }
        let next_offset = (index < total).then_some(index);

        Ok(to_value(&HistoryResult {
            session_id: session_id.to_owned(),
            total,
            offset,
            messages,
            next_offset,
        }))
    }

    /// The sandbox sentence clients show, with the current network mode in it.
    fn sandbox_text(&self) -> String {
        match &self.network {
            None => self.sandbox_status.clone(),
            Some(switch) => match switch.get() {
                typic_core::tools::sandbox::Network::Trusted { hosts } => format!(
                    "bubblewrap: commands run in a sandbox; network trusted ({} hosts)",
                    hosts.len()
                ),
                other => format!(
                    "bubblewrap: commands run in a sandbox; network {}",
                    other.name()
                ),
            },
        }
    }

    /// Changes the network mode for the commands that start from now on.
    fn set_network(&self, mode: &str) -> Outcome {
        if mode.len() > 32 {
            return Err(ServiceError::new(
                codes::INVALID_REQUEST,
                "the network mode name is too long",
            ));
        }
        let Some(switch) = &self.network else {
            return Err(ServiceError::new(
                codes::INVALID_REQUEST,
                "commands are switched off on this service",
            ));
        };
        switch
            .set_mode(mode)
            .map_err(|message| ServiceError::new(codes::INVALID_REQUEST, message))?;
        Ok(to_value(&typic_protocol::wire::NetworkResult {
            mode: mode.to_owned(),
            sandbox: self.sandbox_text(),
        }))
    }

    /// Forgets the approvals for the folder of a chat, in the file and in every chat open there.
    fn forget_approvals(&self, session_id: &str) -> Outcome {
        let entry = self.entry(session_id)?;
        let folder = entry.meta().workspace.clone();
        self.approvals.forget(&folder).map_err(|e| {
            ServiceError::new(codes::INTERNAL, format!("cannot forget the approvals: {e}"))
        })?;
        for open in lock(&self.sessions).values() {
            if open.meta().workspace == folder {
                lock(&open.grants).clear();
            }
        }
        Ok(to_value(&Empty {}))
    }

    fn undo(&self, session_id: &str) -> Outcome {
        let entry = self.entry(session_id)?;
        // Claim the chat so no turn can change files while the undo runs.
        if !entry.try_claim_turn(CancelToken::new()) {
            return Err(ServiceError::new(
                codes::BUSY,
                "the chat has a turn in progress",
            ));
        }
        let result = match &self.undo_root {
            None => Err("undo is not available in this service".to_owned()),
            Some(root) => crate::undo::FileUndoLog::open(root.join(session_id))
                .undo_last_within(Some(&entry.meta().workspace)),
        };
        entry.release_turn();
        match result {
            Ok(path) => Ok(to_value(&typic_protocol::wire::UndoResult {
                path: path.map(|p| p.display().to_string()),
            })),
            Err(message) => Err(ServiceError::new(codes::INTERNAL, message)),
        }
    }

    fn delete_session(&self, session_id: &str) -> Outcome {
        if !is_valid_session_id(session_id) {
            return Err(ServiceError::new(
                codes::INVALID_REQUEST,
                "invalid session id",
            ));
        }
        // Always obtain the cached entry, loading it from disk if needed, before deleting.
        // Checking only the map here would let a concurrent SendMessage load and claim the
        // session while the file is being removed.
        let loaded = match self.entry(session_id) {
            Ok(entry) => Some(entry),
            Err(error) if error.code == codes::NOT_FOUND => None,
            Err(error) => return Err(error),
        };
        // Claim the session so no turn can start while its file is removed.
        if let Some(entry) = &loaded {
            if !entry.try_claim_turn(CancelToken::new()) {
                return Err(ServiceError::new(
                    codes::BUSY,
                    "the session has a turn in progress",
                ));
            }
        }
        match self.store.delete(session_id) {
            Ok(()) => {
                lock(&self.sessions).remove(session_id);
                // Undo backups contain the previous contents of files the chat changed.
                // Deleting the chat must not leave them behind.
                if let Some(root) = &self.undo_root {
                    let _ = std::fs::remove_dir_all(root.join(session_id));
                }
                Ok(to_value(&Empty {}))
            }
            Err(error) => {
                if let Some(entry) = &loaded {
                    entry.release_turn();
                }
                Err(store_error(error))
            }
        }
    }

    fn send_message(
        self: &Arc<Self>,
        session_id: &str,
        text: String,
        attachments: Vec<typic_protocol::wire::Attachment>,
    ) -> Outcome {
        if text.trim().is_empty() && attachments.is_empty() {
            return Err(ServiceError::new(
                codes::INVALID_REQUEST,
                "message is empty",
            ));
        }
        if text.len() > MAX_INPUT_BYTES {
            return Err(ServiceError::new(
                codes::INVALID_REQUEST,
                format!("message exceeds {MAX_INPUT_BYTES} bytes"),
            ));
        }
        let entry = self.entry(session_id)?;
        let attachments =
            read_attachments(&entry.meta().workspace, &self.hidden_paths, &attachments)?;

        let cancel = CancelToken::new();
        if !entry.try_claim_turn(cancel.clone()) {
            return Err(ServiceError::new(
                codes::BUSY,
                "a turn is already running in this session",
            ));
        }
        if self.active_turns.fetch_add(1, Ordering::AcqRel) >= self.max_concurrent_turns {
            self.active_turns.fetch_sub(1, Ordering::AcqRel);
            entry.release_turn();
            return Err(ServiceError::new(
                codes::TOO_MANY_TURNS,
                "the service is at its concurrent-turn limit; try again shortly",
            ));
        }

        let service = Arc::clone(self);
        let worker_entry = Arc::clone(&entry);
        let spawned = thread::Builder::new()
            .name(format!("typic-turn-{session_id}"))
            .spawn(move || service.run_turn(worker_entry, text, attachments, cancel));
        if let Err(error) = spawned {
            eprintln!("typic: cannot start a turn worker: {error}");
            self.active_turns.fetch_sub(1, Ordering::AcqRel);
            entry.release_turn();
            return Err(ServiceError::new(
                codes::INTERNAL,
                "cannot start a turn worker",
            ));
        }
        Ok(to_value(&Empty {}))
    }

    /// Body of a turn's worker thread.
    fn run_turn(
        self: Arc<Self>,
        entry: Arc<SessionEntry>,
        text: String,
        attachments: Vec<typic_core::Attachment>,
        cancel: CancelToken,
    ) {
        {
            let _gate = lock(&entry.event_gate);
            entry.broadcast(SessionEvent::TurnStarted);
        }
        let outcome = self.execute_turn(&entry, &text, attachments, &cancel);
        self.update_cost(&entry);

        // Queue the outcome before releasing the turn. Otherwise another client can claim the
        // session and emit its `turn_started` before this turn's `turn_finished`, which the
        // protocol promises is always the last event of a turn. The queue is written before
        // the release, so a client reacting to the event still finds the session free.
        let _gate = lock(&entry.event_gate);
        entry.broadcast(convert::outcome(&outcome));
        entry.release_turn();
        self.active_turns.fetch_sub(1, Ordering::AcqRel);
    }

    /// Recomputes a chat's cost from its stored model calls and broadcasts it when it changed.
    fn update_cost(&self, entry: &SessionEntry) {
        let meta = entry.meta();
        let Some(provider) = self.providers.get(&meta.provider) else {
            return;
        };
        let (input_price, output_price) = (provider.input_price, provider.output_price);
        if input_price.is_none() && output_price.is_none() {
            return;
        }
        let session = entry.lock_session();
        let mut micros = 0f64;
        for message in &session.messages {
            let Message::Assistant {
                stats: Some(stats), ..
            } = message
            else {
                continue;
            };
            micros += stats.input_tokens as f64 * input_price.unwrap_or(0.0)
                + stats.output_tokens as f64 * output_price.unwrap_or(0.0);
        }
        drop(session);
        let micros = micros.max(0.0).round() as u64;
        if micros == meta.cost_micros {
            return;
        }
        let warning = self
            .max_cost_usd
            .is_some_and(|budget| budget > 0.0 && micros as f64 / 1_000_000.0 >= budget * 0.8);
        {
            let mut meta = lock(&entry.meta);
            meta.cost_micros = micros;
            if let Err(error) = self.store.update_meta(&meta) {
                eprintln!("typic: could not save the chat cost: {error}");
            }
        }
        entry.broadcast(SessionEvent::CostUpdated {
            cost_usd: micros as f64 / 1_000_000.0,
            budget_usd: self.max_cost_usd,
            warning,
        });
    }

    fn execute_turn(
        &self,
        entry: &SessionEntry,
        text: &str,
        attachments: Vec<typic_core::Attachment>,
        cancel: &CancelToken,
    ) -> TurnOutcome {
        self.execute_turn_at(entry, text, attachments, cancel, 0)
    }

    fn execute_turn_at(
        &self,
        entry: &SessionEntry,
        text: &str,
        attachments: Vec<typic_core::Attachment>,
        cancel: &CancelToken,
        depth: usize,
    ) -> TurnOutcome {
        let mut meta = entry.meta();
        let Some(configured) = self.providers.get(&meta.provider) else {
            return TurnOutcome::Failed(format!(
                "provider `{}` is no longer configured",
                meta.provider
            ));
        };
        let mut session = entry.lock_session();
        if let Some(root) = &self.undo_root {
            crate::undo::RedoLog::open(root.join(&meta.id)).clear();
        }
        // Record a rewind point before the user's message is added by the runtime.
        let undo_mark = self
            .undo_root
            .as_ref()
            .map(|root| crate::undo::FileUndoLog::open(root.join(&meta.id)).mark())
            .unwrap_or(0);
        meta.checkpoints.push(typic_core::Checkpoint {
            message_index: session.messages.len(),
            undo_mark,
            created_ms: typic_core::ids::now_millis(),
        });
        if meta.checkpoints.len() > 200 {
            let excess = meta.checkpoints.len() - 200;
            meta.checkpoints.drain(0..excess);
        }
        if self.store.update_meta(&meta).is_ok() {
            *lock(&entry.meta) = meta.clone();
        }
        // Pick up a model, mode or plan changed since the previous turn.
        session.meta = meta.clone();
        *lock(&entry.before_turn) = Some(session.messages.clone());
        // The first message names the chat, so the list can say what each one is about.
        let first_message = !session
            .messages
            .iter()
            .any(|m| matches!(m, Message::User { .. }));
        if first_message && entry.title().is_none() {
            let title = title_from(text);
            if self.store.set_title(&meta.id, &title).is_ok() {
                entry.remember_title(title.clone());
                // Keep the in-memory snapshot in step too, or the next turn's checkpoint update
                // would write `title: None` over the title that was just saved.
                meta.title = Some(title.clone());
                session.meta.title = Some(title);
                *lock(&entry.meta) = meta.clone();
            }
        }
        let host = ServiceHost {
            service: self,
            entry,
            depth,
            undo: self
                .undo_root
                .as_ref()
                .map(|root| crate::undo::FileUndoLog::open(root.join(&meta.id))),
        };
        let limits = limits_for(entry.runtime.limits(), configured);
        let runtime = entry.runtime.with_limits(limits);
        let expanded = self.expand_mentions(&meta.workspace, text);
        let result = panic::catch_unwind(AssertUnwindSafe(|| {
            runtime.run_turn_with_attachments(
                &mut session,
                &expanded,
                attachments,
                configured.provider.as_ref(),
                &meta.model,
                &host,
                cancel,
            )
        }));
        *lock(&entry.before_turn) = None;
        result.unwrap_or_else(|_| {
            eprintln!("typic: a turn in session {} panicked", meta.id);
            TurnOutcome::Failed("internal error while running the turn".to_owned())
        })
    }
}

/// The service's side of a turn: events fan out to subscribers, messages go to storage,
/// and permission questions go to whichever client is watching the session.
struct ServiceHost<'a> {
    service: &'a Service,
    entry: &'a SessionEntry,
    depth: usize,
    undo: Option<crate::undo::FileUndoLog>,
}

impl ServiceHost<'_> {
    fn undo_log(&self) -> Option<&dyn typic_core::UndoLog> {
        self.undo
            .as_ref()
            .map(|log| log as &dyn typic_core::UndoLog)
    }
}

impl Host for ServiceHost<'_> {
    fn on_event(&self, event: Event) {
        if let Some(audit) = &self.service.audit {
            let session_id = self.entry.meta().id;
            match &event {
                Event::ToolCallStarted {
                    call_id,
                    tool,
                    arguments,
                } => audit.record(serde_json::json!({
                    "session_id": session_id,
                    "kind": "tool_started",
                    "call_id": call_id,
                    "tool": tool,
                    "arguments": crate::convert::preview(arguments, 4096),
                })),
                Event::ToolCallFinished {
                    call_id,
                    tool,
                    is_error,
                    output,
                } => audit.record(serde_json::json!({
                    "session_id": session_id,
                    "kind": "tool_finished",
                    "call_id": call_id,
                    "tool": tool,
                    "is_error": is_error,
                    "output": crate::convert::preview(output, 4096),
                })),
                _ => {}
            }
        }
        self.entry.broadcast(convert::event(event));
    }

    fn update_plan(&self, steps: Vec<typic_core::PlanStep>) -> Result<(), String> {
        let snapshot = {
            let mut meta = lock(&self.entry.meta);
            meta.plan = steps.clone();
            meta.clone()
        };
        self.service
            .store
            .update_meta(&snapshot)
            .map_err(|error| format!("could not save the plan: {error}"))?;
        self.entry.broadcast(SessionEvent::PlanUpdated {
            steps: convert::plan(&steps),
        });
        Ok(())
    }

    fn spawn_agent(&self, description: &str, prompt: &str) -> Result<String, String> {
        if self.depth >= 1 {
            return Err("subagents cannot start more subagents".to_owned());
        }
        self.service
            .spawn_child(self.entry, description, prompt, self.depth + 1)
    }

    fn run_hook(&self, event: &str, payload: Value) -> Result<Option<String>, String> {
        if self.service.hooks.is_empty() {
            return Ok(None);
        }
        self.service
            .hooks
            .run(event, &self.entry.meta().workspace, &payload)
    }

    fn start_job(&self, command: &str, timeout_secs: u64) -> Result<String, String> {
        let exec = self
            .service
            .runtime
            .tools()
            .get("exec")
            .cloned()
            .ok_or_else(|| "commands are not available in this service".to_owned())?;
        let meta = self.entry.meta();
        Ok(self.entry.jobs.start(
            exec,
            command.to_owned(),
            timeout_secs,
            meta.workspace,
            self.service.hidden_paths.clone(),
        ))
    }

    fn job_output(&self, id: &str) -> Result<Option<(String, String)>, String> {
        Ok(self.entry.jobs.output(id))
    }

    fn job_kill(&self, id: &str) -> Result<bool, String> {
        Ok(self.entry.jobs.kill(id))
    }

    fn job_list(&self) -> Result<String, String> {
        Ok(self.entry.jobs.list())
    }

    fn diagnostics(&self, path: &str) -> Result<Option<String>, String> {
        let workspace = self.entry.meta().workspace;
        let joined = workspace.join(path);
        let path = joined
            .canonicalize()
            .map_err(|_| format!("cannot find `{path}`"))?;
        if !path.starts_with(&workspace) {
            return Err("the file is outside this chat's folder".to_owned());
        }
        self.service.lsp.diagnostics(&workspace, &path)
    }

    fn on_message(&self, message: &Message) -> Result<(), String> {
        self.service
            .store
            .append(&self.entry.meta().id, message)
            .map_err(|e| e.to_string())
    }

    fn request_permission(&self, request: &PermissionRequest, cancel: &CancelToken) -> bool {
        self.entry
            .ask_permission(request, cancel, self.service.permission_timeout)
    }

    fn undo_log(&self) -> Option<&dyn typic_core::UndoLog> {
        ServiceHost::undo_log(self)
    }
}

/// Runtime state for one session that is loaded in memory.
pub(crate) struct SessionEntry {
    meta: Mutex<SessionMeta>,
    /// The project's policy and limits, sharing the service's tools.
    runtime: Runtime,
    /// The title as it is known now. A chat is named from its first message, after the entry
    /// was created, so this can differ from `meta.title`.
    title: Mutex<Option<String>>,
    session: Mutex<Session>,
    /// Holds the running turn's cancel token. `Some` means a turn is active. Claiming,
    /// releasing and cancelling all go through this lock, so they cannot interleave.
    turn: Mutex<Option<CancelToken>>,
    /// Orders a turn's first and last events with the next turn's first event.
    event_gate: Mutex<()>,
    seq: AtomicU64,
    next_request_id: AtomicU64,
    subscribers: Mutex<Vec<Subscriber>>,
    pending: Mutex<HashMap<u64, mpsc::Sender<Answer>>>,
    /// The question waiting for an answer, with the sequence number it was sent under, so a
    /// client that subscribes while it is open is asked too.
    open_question: Mutex<Option<(u64, SessionEvent)>>,
    /// The messages as they stood when the running turn began, for reading history mid-turn.
    /// Empty between turns, so it costs nothing while the chat is idle.
    before_turn: Mutex<Option<Vec<typic_core::Message>>>,
    /// Capabilities the user approved for the rest of this chat ("always").
    grants: Mutex<HashSet<Capability>>,
    /// Background commands started in this chat.
    jobs: crate::jobs::JobRegistry,
    /// Where "always" answers are remembered for the folder.
    approvals: Arc<crate::approvals::Approvals>,
}

/// A user's answer to one permission request.
#[derive(Clone, Copy)]
struct Answer {
    allow: bool,
    remember: bool,
}

struct Subscriber {
    connection: u64,
    outbox: Arc<Outbox>,
}

impl SessionEntry {
    fn new(
        session: Session,
        approvals: Arc<crate::approvals::Approvals>,
        runtime: Runtime,
    ) -> Self {
        let grants = approvals.grants(&session.meta.workspace);
        Self {
            title: Mutex::new(session.meta.title.clone()),
            meta: Mutex::new(session.meta.clone()),
            runtime,
            session: Mutex::new(session),
            turn: Mutex::new(None),
            event_gate: Mutex::new(()),
            seq: AtomicU64::new(0),
            next_request_id: AtomicU64::new(0),
            subscribers: Mutex::new(Vec::new()),
            pending: Mutex::new(HashMap::new()),
            open_question: Mutex::new(None),
            before_turn: Mutex::new(None),
            grants: Mutex::new(grants),
            jobs: crate::jobs::JobRegistry::default(),
            approvals,
        }
    }

    fn lock_session(&self) -> MutexGuard<'_, Session> {
        lock(&self.session)
    }

    fn title(&self) -> Option<String> {
        lock(&self.title).clone()
    }

    /// A snapshot of this session's metadata.
    fn meta(&self) -> SessionMeta {
        lock(&self.meta).clone()
    }

    fn remember_title(&self, title: String) {
        *lock(&self.title) = Some(title);
    }

    fn turn_active(&self) -> bool {
        lock(&self.turn).is_some()
    }

    fn try_claim_turn(&self, cancel: CancelToken) -> bool {
        let mut turn = lock(&self.turn);
        if turn.is_some() {
            return false;
        }
        *turn = Some(cancel);
        true
    }

    fn release_turn(&self) {
        *lock(&self.turn) = None;
    }

    /// Requests cancellation. Returns whether a turn was running.
    fn cancel_turn(&self) -> bool {
        match lock(&self.turn).as_ref() {
            Some(cancel) => {
                cancel.cancel();
                true
            }
            None => false,
        }
    }

    fn subscribe(&self, connection: u64, outbox: Arc<Outbox>) {
        {
            let mut subscribers = lock(&self.subscribers);
            if subscribers.iter().any(|s| s.connection == connection) {
                return;
            }
            subscribers.push(Subscriber {
                connection,
                outbox: Arc::clone(&outbox),
            });
        }
        // A question asked before this client arrived is still waiting: ask it here too.
        if let Some((seq, event)) = lock(&self.open_question).clone() {
            let _ = outbox.send(self.frame_line(seq, event));
        }
    }

    fn unsubscribe(&self, connection: u64) {
        lock(&self.subscribers).retain(|s| s.connection != connection);
    }

    fn has_subscribers(&self) -> bool {
        !lock(&self.subscribers).is_empty()
    }

    /// Sends an event to every subscriber. A subscriber whose queue is full has stopped
    /// reading, so it is disconnected rather than allowed to stall the turn.
    fn broadcast(&self, event: SessionEvent) {
        let seq = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        self.send_all(seq, event);
    }

    fn send_all(&self, seq: u64, event: SessionEvent) {
        let mut subscribers = lock(&self.subscribers);
        if subscribers.is_empty() {
            return;
        }
        let line = self.frame_line(seq, event);
        subscribers.retain(|s| s.outbox.send(Arc::clone(&line)));
    }

    /// One event as the line a client reads.
    fn frame_line(&self, seq: u64, event: SessionEvent) -> Arc<str> {
        let frame = ServerFrame::Event {
            session_id: self.meta().id.clone(),
            seq,
            event,
        };
        let mut line = serde_json::to_string(&frame).expect("frames always serialise");
        line.push('\n');
        Arc::from(line)
    }

    /// Asks a subscribed client whether a tool call may run. Denies immediately when no
    /// client is watching, when the wait times out, and when the turn is cancelled.
    fn ask_permission(
        &self,
        request: &PermissionRequest,
        cancel: &CancelToken,
        timeout: Duration,
    ) -> bool {
        if cancel.is_cancelled() {
            return false;
        }
        if lock(&self.grants).contains(&request.capability) {
            return true;
        }
        if !self.has_subscribers() {
            return false;
        }
        let request_id = self.next_request_id.fetch_add(1, Ordering::Relaxed) + 1;
        let (tx, rx) = mpsc::channel::<Answer>();
        lock(&self.pending).insert(request_id, tx);

        let question = SessionEvent::PermissionRequested {
            request_id,
            call_id: request.call_id.clone(),
            tool: request.tool.clone(),
            capability: request.capability.as_str().to_owned(),
            summary: request.summary.clone(),
            preview: request.preview.clone(),
        };
        // Kept before it is sent, so a client subscribing in between cannot miss it.
        let seq = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        *lock(&self.open_question) = Some((seq, question.clone()));
        self.send_all(seq, question);

        let deadline = Instant::now() + timeout;
        let answer = loop {
            match rx.recv_timeout(POLL) {
                Ok(answer) => break Some(answer),
                Err(RecvTimeoutError::Timeout) => {
                    if cancel.is_cancelled()
                        || Instant::now() >= deadline
                        || !self.has_subscribers()
                    {
                        break None;
                    }
                }
                Err(RecvTimeoutError::Disconnected) => break None,
            }
        };

        lock(&self.pending).remove(&request_id);
        *lock(&self.open_question) = None;
        // An answer that arrived at the same time as a cancellation does not authorise work.
        let allowed = answer.is_some_and(|a| a.allow) && !cancel.is_cancelled();
        if let Some(Answer {
            allow: true,
            remember: true,
        }) = answer
        {
            lock(&self.grants).insert(request.capability);
            // A failure to write the file only means the approval is not kept for next time.
            let _ = self
                .approvals
                .remember(&self.meta().workspace, request.capability);
        }
        self.broadcast(SessionEvent::PermissionResolved {
            request_id,
            allowed,
        });
        allowed
    }

    fn answer_permission(&self, request_id: u64, allow: bool, remember: bool) -> bool {
        match lock(&self.pending).remove(&request_id) {
            Some(sender) => {
                let _ = sender.send(Answer { allow, remember });
                true
            }
            None => false,
        }
    }
}

/// The folder a new chat works in: the one the client named, else the service default.
/// It must exist, and it is stored in its canonical form.
fn resolve_folder(requested: Option<&str>, default: &Path) -> Result<PathBuf, ServiceError> {
    let raw = match requested {
        Some(path) if !path.trim().is_empty() => PathBuf::from(path),
        _ => default.to_path_buf(),
    };
    let folder = raw.canonicalize().map_err(|_| {
        ServiceError::new(
            codes::INVALID_REQUEST,
            format!("the folder {} does not exist", raw.display()),
        )
    })?;
    if folder.parent().is_none() {
        return Err(ServiceError::new(
            codes::INVALID_REQUEST,
            "Typic will not work in the root of the disk. Choose a project folder.",
        ));
    }
    if ["/proc", "/sys", "/dev", "/etc", "/boot", "/run"]
        .iter()
        .any(|reserved| {
            let reserved = Path::new(reserved);
            folder == reserved || folder.starts_with(reserved)
        })
    {
        return Err(ServiceError::new(
            codes::INVALID_REQUEST,
            "Typic will not work in a system folder. Choose a project folder.",
        ));
    }
    if !folder.is_dir() {
        return Err(ServiceError::new(
            codes::INVALID_REQUEST,
            format!("{} is not a folder", folder.display()),
        ));
    }
    Ok(folder)
}

/// Reads explicit attachments from inside the workspace into bounded base64 message parts.
fn read_attachments(
    workspace: &Path,
    hidden: &[PathBuf],
    list: &[typic_protocol::wire::Attachment],
) -> Result<Vec<typic_core::Attachment>, ServiceError> {
    use base64::Engine;
    if list.len() > 10 {
        return Err(ServiceError::new(
            codes::INVALID_REQUEST,
            "a message may have at most 10 attachments",
        ));
    }
    let mut total = 0usize;
    let mut out = Vec::with_capacity(list.len());
    for attachment in list {
        let joined = workspace.join(&attachment.path);
        let path = joined.canonicalize().map_err(|_| {
            ServiceError::new(
                codes::INVALID_REQUEST,
                format!("attachment `{}` was not found", attachment.path),
            )
        })?;
        if !path.starts_with(workspace)
            || typic_core::tools::is_hidden(&path, hidden)
            || typic_core::tools::is_sensitive(&path)
        {
            return Err(ServiceError::new(
                codes::INVALID_REQUEST,
                format!("attachment `{}` is not allowed", attachment.path),
            ));
        }
        let mime = match path
            .extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str()
        {
            "png" => "image/png",
            "jpg" | "jpeg" => "image/jpeg",
            "gif" => "image/gif",
            "webp" => "image/webp",
            "pdf" => "application/pdf",
            other => {
                return Err(ServiceError::new(
                    codes::INVALID_REQUEST,
                    format!("attachments must be images or PDFs, not `{other}`"),
                ));
            }
        };
        let metadata = std::fs::metadata(&path).map_err(|e| {
            ServiceError::new(
                codes::INVALID_REQUEST,
                format!("cannot read attachment: {e}"),
            )
        })?;
        if !metadata.is_file() || metadata.len() > 8 * 1024 * 1024 {
            return Err(ServiceError::new(
                codes::INVALID_REQUEST,
                "each attachment must be a file no larger than 8 MiB",
            ));
        }
        total = total.saturating_add(metadata.len() as usize);
        if total > 24 * 1024 * 1024 {
            return Err(ServiceError::new(
                codes::INVALID_REQUEST,
                "attachments are larger than 24 MiB together",
            ));
        }
        let bytes = std::fs::read(&path).map_err(|e| {
            ServiceError::new(
                codes::INVALID_REQUEST,
                format!("cannot read attachment: {e}"),
            )
        })?;
        out.push(typic_core::Attachment {
            name: path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("attachment")
                .to_owned(),
            mime: mime.to_owned(),
            data: base64::engine::general_purpose::STANDARD.encode(bytes),
        });
    }
    Ok(out)
}

/// A turn's context budget from the model's window, capped by the configured byte budget.
///
/// Tokens are converted at a deliberately conservative four bytes per token. The reserve
/// covers the reply and the system/tool overhead, so a 32k model does not receive a 128k-token
/// prompt.
fn limits_for(base: Limits, provider: &ProviderEntry) -> Limits {
    let Some(window) = provider.context_window.filter(|window| *window > 0) else {
        return base;
    };
    let reserve = provider
        .max_output_tokens
        .unwrap_or(4096)
        .saturating_add((window / 20).max(1024));
    let usable = window.saturating_sub(reserve).max(1024);
    let bytes = usize::try_from(usable.saturating_mul(4))
        .unwrap_or(usize::MAX)
        .clamp(4 * 1024, 64 * 1024 * 1024);
    Limits {
        context_budget_bytes: base.context_budget_bytes.min(bytes),
        ..base
    }
}

/// The built-in instructions for a new chat. It names the folder so the model knows where
/// relative paths point.
pub fn default_system_prompt(folder: &Path) -> String {
    format!(
        "You are Typic, a helpful assistant working in the folder {}. \
         Use the available tools to look at and change files and to run commands when a task needs them. \
         Paths are relative to that folder. Be concise and tell the user what you did.",
        folder.display()
    )
}

/// Drops idle conversations beyond the cache limit. The just-created entry is kept, and an
/// active turn is never evicted; a subscriber still holding an evicted entry keeps it alive.
fn trim_sessions(sessions: &mut HashMap<String, Arc<SessionEntry>>, keep: &str) {
    if sessions.len() <= MAX_CACHED_SESSIONS {
        return;
    }
    let excess = sessions.len() - MAX_CACHED_SESSIONS;
    let mut candidates: Vec<String> = sessions
        .iter()
        .filter(|(id, entry)| {
            id.as_str() != keep && !entry.turn_active() && !entry.has_subscribers()
        })
        .map(|(id, _)| id.clone())
        .take(excess)
        .collect();
    // A stable order makes the cache deterministic when several chats are equally idle.
    candidates.sort();
    for id in candidates {
        sessions.remove(&id);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn to_value<T: Serialize>(value: &T) -> Value {
    serde_json::to_value(value).expect("response payloads always serialise")
}

fn store_error(error: StoreError) -> ServiceError {
    match error {
        StoreError::NotFound(id) => {
            ServiceError::new(codes::NOT_FOUND, format!("session `{id}` not found"))
        }
        StoreError::AlreadyExists(id) => ServiceError::new(
            codes::ALREADY_EXISTS,
            format!("session `{id}` already exists"),
        ),
        StoreError::InvalidId(_) => ServiceError::new(codes::INVALID_REQUEST, "invalid session id"),
        StoreError::Storage(message) => {
            eprintln!("typic: storage error: {message}");
            ServiceError::new(codes::INTERNAL, "storage error; see the service log")
        }
    }
}

/// Chats a search returns at most.
const MAX_SEARCH_HITS: usize = 50;
/// Chats examined by one search. Newest chats are searched first, so this bounds disk work.
const MAX_SEARCH_SESSIONS: usize = 10_000;
/// Chats a session list returns at most. The list is a UI aid, not an export format; a very
/// large account must not make a single frame exceed the protocol limit.
const MAX_LISTED_SESSIONS: usize = 1000;
/// Soft byte budget for one `list_sessions` response.
const MAX_LIST_BYTES: usize = 512 * 1024;
/// Idle conversations kept fully in memory. Longer histories are reloaded from disk when a
/// chat is opened again; a busy chat is never evicted.
const MAX_CACHED_SESSIONS: usize = 64;
/// Longest title taken from a first message.
const MAX_TITLE_CHARS: usize = 60;

/// A chat title from its first message: the first line, shortened.
pub(crate) fn title_from(text: &str) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("Untitled chat");
    if line.chars().count() <= MAX_TITLE_CHARS {
        line.to_owned()
    } else {
        line.chars().take(MAX_TITLE_CHARS - 1).collect::<String>() + "…"
    }
}

/// Maps a byte offset in `text.to_lowercase()` back to the byte offset of the original
/// character that produced it. Lowercasing can make one character several (`İ` becomes `i`
/// plus a combining dot), so the offsets cannot be reused directly. This scans the text but
/// does not build a per-byte table, which would cost eight times the message size.
fn original_offset(text: &str, folded_offset: usize) -> usize {
    let mut folded = 0usize;
    for (original, character) in text.char_indices() {
        if folded >= folded_offset {
            return original;
        }
        for lower in character.to_lowercase() {
            let next = folded + lower.len_utf8();
            if next > folded_offset {
                return original;
            }
            folded = next;
        }
    }
    text.len()
}

/// About forty characters of `text` around the match at byte `at`, with the match in view.
fn snippet(text: &str, at: usize, match_len: usize) -> String {
    let start = text[..at]
        .char_indices()
        .rev()
        .nth(20)
        .map_or(0, |(i, _)| i);
    let end_from = (at + match_len).min(text.len());
    let end = text[end_from..]
        .char_indices()
        .nth(20)
        .map_or(text.len(), |(i, _)| end_from + i);
    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    out.push_str(text[start..end].replace('\n', " ").trim());
    if end < text.len() {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod search_tests {
    use super::*;

    #[test]
    fn titles_come_from_the_first_line_and_are_shortened() {
        assert_eq!(
            title_from("  summarise the readme\nthen more"),
            "summarise the readme"
        );
        assert!(title_from(&"word ".repeat(40)).chars().count() <= MAX_TITLE_CHARS);
        assert_eq!(title_from("\n\n"), "Untitled chat");
    }

    #[test]
    fn a_snippet_keeps_the_match_in_view() {
        let text = "the quick brown fox jumps over the lazy dog near the river bank today";
        let at = text.find("lazy").unwrap();
        let shown = snippet(text, at, 4);
        assert!(shown.contains("lazy"), "{shown}");
        assert!(shown.starts_with('…') && shown.ends_with('…'), "{shown}");
    }

    #[test]
    fn folding_unicode_keeps_match_offsets_on_character_boundaries() {
        let text = "İstanbul: the note is here";
        let folded = text.to_lowercase();
        let at = folded.find("note").unwrap();
        let original = original_offset(text, at);
        let end = original_offset(text, at + "note".len());
        let shown = snippet(text, original, end - original);
        assert!(shown.contains("note"), "{shown}");
        assert!(text.is_char_boundary(original));
        assert_eq!(&text[original..end], "note");
    }
}
