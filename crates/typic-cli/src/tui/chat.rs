//! The chat screen's state: the conversation, the input box, approvals and dialogs.
//!
//! Like the setup page, this module decides and returns [`Effect`]s; the app sends the
//! requests and feeds the answers back.

use std::cell::{Cell, RefCell};
use std::collections::{HashSet, VecDeque};

use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Rect;
use typic_protocol::ErrorBody;
use typic_protocol::codes;
use typic_protocol::wire::{
    Attachment as WireAttachment, HistoryResult, Message as WireMessage, ModelStats, PlanStep,
    Request, SearchHit, SessionEvent, SessionInfo, SessionListResult, SessionResult,
};

use super::app::{Effect, Pending};
use super::clipboard;
use super::input::{TextInput, edit};
use super::picker::Picker;
use super::transcript::{self, Block, Cache, Entry, Toggle, ToolState, stats_summary};
use crate::format;

/// A question Typic has asked: may it run something that needs approval?
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asked {
    pub request_id: u64,
}

/// A dialog drawn over the chat.
pub enum Overlay {
    Help,
    /// The command palette (ctrl+k): every command, narrowed as you type.
    Palette(Picker<PaletteItem>),
    /// Other chats, newest first. The picker is empty until the list arrives.
    Sessions(Picker<SessionInfo>),
    /// Asks before a chat is deleted.
    Delete(SessionInfo),
    /// Time, speed, tokens and context for this chat.
    Stats,
    /// Chats that contain the text typed in the search box. Enter searches, then opens.
    Search(Picker<SearchHit>),
    /// The working tree's diff.
    Diff(String),
    /// Files to mention with `@`.
    Files(Picker<String>),
    /// A read-only text panel.
    Text {
        title: String,
        body: String,
    },
}

/// One entry in the command palette.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaletteItem {
    pub label: &'static str,
    pub detail: &'static str,
    /// The key that does the same thing, when there is one.
    pub key: &'static str,
    /// The slash command it runs.
    pub word: &'static str,
}

const COMMANDS: &[PaletteItem] = &[
    PaletteItem {
        label: "New chat",
        detail: "start another chat in this folder",
        key: "",
        word: "new",
    },
    PaletteItem {
        label: "Switch model",
        detail: "change the AI service or model",
        key: "",
        word: "model",
    },
    PaletteItem {
        label: "Your chats",
        detail: "open another chat",
        key: "ctrl+o",
        word: "chats",
    },
    PaletteItem {
        label: "Verbose",
        detail: "show reasoning and tool output",
        key: "f2",
        word: "verbose",
    },
    PaletteItem {
        label: "Expand all",
        detail: "open or fold every block on screen",
        key: "ctrl+t",
        word: "expand",
    },
    PaletteItem {
        label: "Stats",
        detail: "time, speed and context for this chat",
        key: "",
        word: "stats",
    },
    PaletteItem {
        label: "Compare plans",
        detail: "switch between build, plan and review modes",
        key: "shift+tab",
        word: "mode",
    },
    PaletteItem {
        label: "Rename chat",
        detail: "give this chat a name that sticks",
        key: "",
        word: "rename",
    },
    PaletteItem {
        label: "Fork chat",
        detail: "copy this conversation into a new chat",
        key: "",
        word: "fork",
    },
    PaletteItem {
        label: "Rewind turn",
        detail: "take back the last turn and its file changes",
        key: "",
        word: "rewind",
    },
    PaletteItem {
        label: "Redo",
        detail: "restore the messages and files removed by /rewind",
        key: "",
        word: "redo",
    },
    PaletteItem {
        label: "Diff",
        detail: "show the uncommitted changes in this folder",
        key: "",
        word: "diff",
    },
    PaletteItem {
        label: "Permission rules",
        detail: "show the ordered allow / ask / deny rules",
        key: "",
        word: "rules",
    },
    PaletteItem {
        label: "Audit",
        detail: "show tool and approval records for this chat",
        key: "",
        word: "audit",
    },
    PaletteItem {
        label: "Review changes",
        detail: "ask for a read-only review of the current diff",
        key: "",
        word: "review",
    },
    PaletteItem {
        label: "Network off",
        detail: "commands have no network at all",
        key: "",
        word: "network off",
    },
    PaletteItem {
        label: "Network trusted",
        detail: "commands reach only the trusted hosts",
        key: "",
        word: "network trusted",
    },
    PaletteItem {
        label: "Network full",
        detail: "commands use the whole network",
        key: "",
        word: "network full",
    },
    PaletteItem {
        label: "Forget approvals",
        detail: "ask again for this folder's \"always\" answers",
        key: "",
        word: "forget",
    },
    PaletteItem {
        label: "Search chats",
        detail: "find a word in any of your chats",
        key: "",
        word: "search",
    },
    PaletteItem {
        label: "Undo change",
        detail: "take back the last file change",
        key: "",
        word: "undo",
    },
    PaletteItem {
        label: "Copy reply",
        detail: "put the last answer on the clipboard",
        key: "",
        word: "copy",
    },
    PaletteItem {
        label: "Export",
        detail: "save this chat as markdown",
        key: "",
        word: "export",
    },
    PaletteItem {
        label: "Stop",
        detail: "stop the reply that is running",
        key: "esc",
        word: "stop",
    },
    PaletteItem {
        label: "Help",
        detail: "list the keys and commands",
        key: "f1",
        word: "help",
    },
    PaletteItem {
        label: "Quit",
        detail: "leave Typic; your chat is saved",
        key: "ctrl+c",
        word: "quit",
    },
];

/// Every typed command, with a one-line description for the inline suggestion list.
const SUGGESTIONS: &[(&str, &str)] = &[
    ("new", "start another chat in this folder"),
    ("model", "change the AI service or model"),
    ("resume", "open another chat in this folder"),
    ("plan", "switch to read-only planning"),
    ("build", "switch back to building"),
    ("mode", "cycle build, plan and review"),
    ("fork", "copy this conversation into a new chat"),
    ("rename", "give this chat a name that sticks"),
    ("redo", "restore what /rewind removed"),
    ("rewind", "take back the last turn and its file changes"),
    ("diff", "show uncommitted changes"),
    ("rules", "show the ordered permission rules"),
    ("audit", "show tool and approval records"),
    ("review", "ask for a read-only review of the current diff"),
    ("compact", "summarise older turns now"),
    ("status", "show model, mode, context and cost"),
    ("context", "show what is filling the context"),
    ("init", "write a starter AGENTS.md"),
    ("search", "find a word in any chat"),
    ("network off", "commands have no network"),
    ("network trusted", "commands reach only trusted hosts"),
    ("network full", "commands use the whole network"),
    ("forget", "ask again for this folder's approvals"),
    ("undo", "take back the last file change"),
    ("verbose", "show reasoning and tool output"),
    ("expand", "open or fold every block"),
    ("stats", "time, speed, tokens, cost and context"),
    ("copy", "put the last reply on the clipboard"),
    ("export", "save this chat as markdown"),
    ("stop", "stop the running reply"),
    ("help", "list keys and commands"),
    ("quit", "leave Typic; your chat is saved"),
];

/// The command palette, with every command shown until something is typed.
pub fn palette() -> Picker<PaletteItem> {
    Picker::new(
        COMMANDS
            .iter()
            .map(|item| (format!("{} {}", item.label, item.detail), *item))
            .collect(),
    )
}

/// The numbers for the stats panel, summed over one chat.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct ChatStats {
    pub replies: usize,
    pub model_ms: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// Tokens per second over the replies whose generation time could be measured.
    pub avg_speed: Option<f64>,
    pub estimated: bool,
    pub tool_calls: usize,
    pub refused: usize,
    pub failed: usize,
}

pub fn chat_stats(entries: &[Entry]) -> ChatStats {
    let mut out = ChatStats::default();
    let mut generated_ms = 0u64;
    let mut generated_tokens = 0u64;
    for entry in entries {
        match entry {
            Entry::Assistant {
                stats: Some(stats), ..
            } => {
                out.replies += 1;
                out.model_ms = out.model_ms.saturating_add(stats.total_ms);
                out.input_tokens = out.input_tokens.saturating_add(stats.input_tokens);
                out.output_tokens = out.output_tokens.saturating_add(stats.output_tokens);
                out.estimated |= stats.estimated;
                if transcript::tokens_per_second(stats).is_some() {
                    generated_tokens = generated_tokens.saturating_add(stats.output_tokens);
                    generated_ms = generated_ms
                        .saturating_add(stats.total_ms.saturating_sub(stats.ttft_ms.unwrap_or(0)));
                }
            }
            Entry::Tool { state, .. } => {
                out.tool_calls += 1;
                match state {
                    ToolState::Blocked(_) => out.refused += 1,
                    ToolState::Failed(_) => out.failed += 1,
                    ToolState::Running | ToolState::Done => {}
                }
            }
            _ => {}
        }
    }
    if generated_ms > 0 {
        out.avg_speed = Some(generated_tokens as f64 * 1000.0 / generated_ms as f64);
    }
    out
}

impl ChatState {
    /// The chat's cost at the prices stored for its model, when both prices are known.
    pub fn cost_usd(&self) -> Option<f64> {
        let (input_price, output_price) = (self.info.input_price?, self.info.output_price?);
        let stats = chat_stats(&self.entries);
        Some(
            (stats.input_tokens as f64 * input_price + stats.output_tokens as f64 * output_price)
                / 1_000_000.0,
        )
    }
}

/// Files under `workspace` offered by the `@` picker, bounded and sorted. Hidden folders and
/// build output are skipped; credential-looking files are never offered.
fn workspace_files(workspace: &str) -> Vec<String> {
    fn walk(
        root: &std::path::Path,
        directory: &std::path::Path,
        out: &mut Vec<String>,
        depth: usize,
    ) {
        if depth > 8 || out.len() >= 2_000 {
            return;
        }
        let Ok(entries) = std::fs::read_dir(directory) else {
            return;
        };
        let mut paths: Vec<std::path::PathBuf> = entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .collect();
        paths.sort();
        for path in paths {
            if out.len() >= 2_000 {
                return;
            }
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if name.starts_with('.')
                || matches!(
                    name,
                    "node_modules" | "target" | "dist" | "build" | "vendor"
                )
            {
                continue;
            }
            let Ok(metadata) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if metadata.file_type().is_symlink() {
                continue;
            }
            if metadata.is_dir() {
                walk(root, &path, out, depth + 1);
            } else if metadata.is_file() && !typic_core::tools::is_sensitive(&path) {
                if let Ok(relative) = path.strip_prefix(root) {
                    out.push(relative.display().to_string());
                }
            }
        }
    }

    let root = std::path::Path::new(workspace);
    let mut files = Vec::new();
    walk(root, root, &mut files, 0);
    files
}

/// The chats offered in the list, optionally only those in one folder.
fn session_items(list: &[SessionInfo], folder: Option<&str>) -> Vec<(String, SessionInfo)> {
    list.iter()
        .filter(|session| folder.is_none_or(|f| session.workspace == f))
        .map(|session| (session_label(session), session.clone()))
        .collect()
}

/// One row in the slash-command completion list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Suggestion {
    pub word: String,
    pub detail: String,
}

/// A message typed while a turn was running, with any files attached to it.
pub struct Queued {
    pub text: String,
    pub attachments: Vec<WireAttachment>,
}

pub struct ChatState {
    pub info: SessionInfo,
    pub entries: Vec<Entry>,
    pub markdown: Cache,
    pub input: TextInput,
    /// The text in the chats search box, and the last text searched for.
    pub search_input: TextInput,
    pub searched: Option<String>,
    /// The laid-out transcript, reused while nothing that affects it has changed.
    pub layout_cache: RefCell<Option<(u64, std::rc::Rc<transcript::Layout>)>>,
    pub busy: bool,
    pub asked: Option<Asked>,
    pub queued: VecDeque<Queued>,
    pub overlay: Option<Overlay>,
    /// Lines scrolled up from the newest message. Zero follows the conversation.
    pub scroll: usize,
    /// Shows reasoning and tool output blocks.
    pub verbose: bool,
    /// Whether the chats list shows only chats in this folder.
    pub sessions_here: bool,
    /// Every chat the service reported, before the folder filter.
    pub session_list: Vec<SessionInfo>,
    /// The service's sandbox status, when it reports one.
    pub sandbox: Option<String>,
    /// The agent's current plan, shown above the composer.
    pub plan: Vec<PlanStep>,
    /// Files attached to the next message.
    pub pending_attachments: Vec<WireAttachment>,
    /// Text the app should open in `$EDITOR`.
    pub edit_request: Option<String>,
    /// Configurable keybindings.
    pub keys: super::keys::KeyBindings,
    /// Slash-command suggestions matching the current input.
    pub suggestions: Vec<Suggestion>,
    /// Selected suggestion.
    pub suggestion_index: usize,
    /// Custom commands discovered for this folder.
    custom_commands: Vec<Suggestion>,
    /// Blocks the user has opened, by entry index.
    pub expanded: HashSet<(usize, Block)>,
    /// Prompt size of the latest model call: how much of the context window is in use.
    pub last_input: Option<u64>,
    /// Where the transcript was drawn last frame, for mouse clicks and wheel scrolling.
    pub view_area: Cell<Rect>,
    pub view_top: Cell<usize>,
    /// The largest scroll offset the last layout allowed.
    pub max_scroll: Cell<usize>,
    pub toggles: RefCell<Vec<Toggle>>,
    pub status: Option<String>,
    /// True while an earlier conversation is being loaded.
    pub loading: bool,
    /// True for a chat created by this client that has not been used yet.
    pub fresh: bool,
    pub tick: u64,
    history_buffer: Vec<WireMessage>,
    /// Events that arrived while the earlier part of a resumed chat was still loading.
    buffered_events: Vec<SessionEvent>,
    sent: Vec<String>,
    recall: Option<usize>,
}

impl ChatState {
    /// A chat that has just started, or one being reopened (`resumed`), whose messages are
    /// still on their way from the service.
    pub fn new(info: SessionInfo, resumed: bool) -> Self {
        let mut entries = Vec::new();
        if !resumed {
            entries.push(Entry::Notice(
                "Ask for anything about the files in this folder. Try “Explain this codebase”, “Run the tests and fix the first failure”, or “Review my uncommitted changes”. Type @ to attach a file; Shift+Tab changes mode. Typic asks before it changes files or runs commands."
                    .to_owned(),
            ));
        }
        let busy = info.busy;
        let plan = info.plan.clone();
        let user = crate::settings::path()
            .parent()
            .map(std::path::Path::to_path_buf);
        let custom_commands =
            crate::custom::discover(std::path::Path::new(&info.workspace), user.as_deref())
                .into_iter()
                .map(|command| Suggestion {
                    word: command.name,
                    detail: if command.description.is_empty() {
                        "custom command".to_owned()
                    } else {
                        command.description
                    },
                })
                .collect();
        Self {
            info,
            entries,
            markdown: Cache::default(),
            input: TextInput::default(),
            search_input: TextInput::default(),
            searched: None,
            layout_cache: RefCell::new(None),
            busy,
            asked: None,
            queued: VecDeque::new(),
            pending_attachments: Vec::new(),
            edit_request: None,
            keys: super::keys::KeyBindings::default(),
            suggestions: Vec::new(),
            suggestion_index: 0,
            custom_commands,
            overlay: None,
            scroll: 0,
            verbose: false,
            sessions_here: true,
            session_list: Vec::new(),
            sandbox: None,
            plan,
            expanded: HashSet::new(),
            last_input: None,
            view_area: Cell::new(Rect::default()),
            view_top: Cell::new(0),
            max_scroll: Cell::new(0),
            toggles: RefCell::new(Vec::new()),
            status: None,
            loading: resumed,
            fresh: !resumed,
            tick: 0,
            history_buffer: Vec::new(),
            buffered_events: Vec::new(),
            sent: Vec::new(),
            recall: None,
        }
    }

    /// A chat created in this run that has no user message yet.
    pub fn is_fresh_and_empty(&self) -> bool {
        self.fresh
            && !self.busy
            && !self
                .entries
                .iter()
                .any(|entry| matches!(entry, Entry::User { .. }))
    }

    /// Whether anything here moves on its own and needs redrawing on a timer.
    pub fn animating(&self) -> bool {
        self.busy || self.loading
    }

    pub fn tick(&mut self) {
        self.tick = self.tick.wrapping_add(1);
    }

    pub fn on_paste(&mut self, text: &str) {
        if self.overlay.is_none() && self.asked.is_none() {
            self.input.insert_str(text);
            self.refresh_suggestions();
        }
    }

    pub fn on_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let ctrl_c =
            key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl_c && self.busy {
            // Stopping is always available, even while a permission question or a dialog is
            // open. A question still open when the turn is cancelled is denied by the service.
            return self.stop();
        }
        if self.asked.is_some() {
            return self.on_asked_key(key);
        }
        if let Some(overlay) = self.overlay.take() {
            let (overlay, effects) = self.on_overlay_key(overlay, key);
            self.overlay = overlay;
            return effects;
        }
        self.on_main_key(key)
    }

    /// A frame from the service about this chat's session.
    pub fn on_event(&mut self, event: SessionEvent) -> Vec<Effect> {
        if self.loading {
            self.buffered_events.push(event);
            return Vec::new();
        }
        match event {
            SessionEvent::TurnStarted => {
                self.busy = true;
                self.status = None;
                Vec::new()
            }
            SessionEvent::TextDelta { text } => {
                self.append_text(&text);
                Vec::new()
            }
            SessionEvent::ToolCallStarted {
                call_id,
                tool,
                arguments,
            } => {
                self.finish_reply();
                self.entries.push(Entry::Tool {
                    id: call_id,
                    name: tool,
                    arguments,
                    state: ToolState::Running,
                    output: String::new(),
                });
                Vec::new()
            }
            SessionEvent::ToolCallFinished {
                call_id,
                is_error,
                output,
                ..
            } => {
                let state = tool_state(is_error, &output);
                for entry in self.entries.iter_mut().rev() {
                    if let Entry::Tool {
                        id,
                        state: slot,
                        output: kept,
                        ..
                    } = entry
                    {
                        if *id == call_id {
                            *slot = state;
                            *kept = output;
                            break;
                        }
                    }
                }
                Vec::new()
            }
            SessionEvent::PermissionRequested {
                request_id,
                capability,
                summary,
                preview,
                ..
            } => {
                self.finish_reply();
                // The question is modal. Leaving a dialog over it would let keys meant for
                // the dialog answer the permission silently.
                self.overlay = None;
                self.suggestions.clear();
                self.entries.push(Entry::Decision {
                    what: format!("{}: {}", capability_phrase(&capability), summary),
                    answer: None,
                    preview,
                });
                self.asked = Some(Asked { request_id });
                Vec::new()
            }
            SessionEvent::PermissionResolved {
                request_id,
                allowed,
            } => {
                if self
                    .asked
                    .as_ref()
                    .is_some_and(|a| a.request_id == request_id)
                {
                    self.asked = None;
                }
                for entry in self.entries.iter_mut().rev() {
                    if let Entry::Decision { answer, .. } = entry {
                        if answer.is_none() {
                            *answer = Some(allowed);
                            break;
                        }
                    }
                }
                Vec::new()
            }
            SessionEvent::ReasoningDelta { text } => {
                self.append_reasoning(&text);
                Vec::new()
            }
            SessionEvent::ModelCall {
                ttft_ms,
                total_ms,
                input_tokens,
                output_tokens,
                estimated,
            } => {
                self.last_input = Some(input_tokens);
                self.attach_stats(ModelStats {
                    ttft_ms,
                    total_ms,
                    input_tokens,
                    output_tokens,
                    estimated,
                });
                Vec::new()
            }
            SessionEvent::TurnFinished { outcome, message } => self.finish_turn(&outcome, message),
            SessionEvent::PlanUpdated { steps } => {
                self.info.plan = steps.clone();
                self.plan = steps;
                Vec::new()
            }
            SessionEvent::SessionRenamed { title } => {
                self.info.title = Some(title);
                Vec::new()
            }
            SessionEvent::ModelChanged { provider, model } => {
                self.info.provider = provider;
                self.info.model = model;
                Vec::new()
            }
            SessionEvent::ModeChanged { mode } => {
                self.info.mode = mode;
                Vec::new()
            }
            SessionEvent::RevertCommitted { .. } | SessionEvent::RedoCommitted { .. } => Vec::new(),
            SessionEvent::CostUpdated {
                cost_usd,
                budget_usd,
                warning,
            } => {
                self.info.cost_usd = cost_usd;
                self.info.budget_usd = budget_usd;
                if warning {
                    self.notice(&format!(
                        "This chat has spent ${cost_usd:.4}{}.",
                        budget_usd
                            .map(|budget| format!(" of its ${budget:.2} cap"))
                            .unwrap_or_default()
                    ));
                }
                Vec::new()
            }
        }
    }

    /// The service answered one of our requests.
    pub fn on_response(
        &mut self,
        kind: Pending,
        result: Option<serde_json::Value>,
        error: Option<ErrorBody>,
    ) -> Vec<Effect> {
        if let Some(error) = error {
            match kind {
                Pending::Send => {
                    self.busy = false;
                    self.status = None;
                }
                Pending::History => self.loading = false,
                _ => {}
            }
            if let Some(Overlay::Sessions(_)) = self.overlay {
                self.overlay = None;
            }
            self.entries.push(Entry::Error(friendly_error(&error)));
            return Vec::new();
        }
        match kind {
            Pending::Send | Pending::Quiet => Vec::new(),
            Pending::Cancel => {
                let cancelled = result
                    .and_then(|v| v.get("cancelled").and_then(serde_json::Value::as_bool))
                    .unwrap_or(false);
                if !cancelled {
                    self.status = None;
                }
                Vec::new()
            }
            Pending::History => self.on_history_page(result),
            Pending::NewChat => {
                match result.and_then(|v| serde_json::from_value::<SessionResult>(v).ok()) {
                    Some(reply) => vec![Effect::Adopt(reply.session)],
                    None => Vec::new(),
                }
            }
            Pending::Fork => {
                match result.and_then(|v| serde_json::from_value::<SessionResult>(v).ok()) {
                    Some(reply) => vec![Effect::Open(reply.session)],
                    None => Vec::new(),
                }
            }
            Pending::Sessions => {
                if let Some(list) =
                    result.and_then(|v| serde_json::from_value::<SessionListResult>(v).ok())
                {
                    self.session_list = list.sessions;
                    let folder = self.sessions_here.then_some(self.info.workspace.as_str());
                    let items = session_items(&self.session_list, folder);
                    if let Some(Overlay::Sessions(picker)) = &mut self.overlay {
                        picker.set_items(items);
                    }
                }
                Vec::new()
            }
            Pending::Delete => {
                self.entries
                    .push(Entry::Notice("That chat was deleted.".to_owned()));
                Vec::new()
            }
            Pending::Network => {
                if let Some(reply) = result.and_then(|v| {
                    serde_json::from_value::<typic_protocol::wire::NetworkResult>(v).ok()
                }) {
                    self.sandbox = Some(reply.sandbox);
                    let note = match reply.mode.as_str() {
                        "full" => "Commands may now reach the whole network, as any program on this computer does. The folder limit still holds.".to_owned(),
                        "trusted" => "Commands may now reach only the trusted hosts; everything else is refused.".to_owned(),
                        _ => "Commands have no network now.".to_owned(),
                    };
                    self.notice(&note);
                    return vec![Effect::SaveNetwork(reply.mode)];
                }
                Vec::new()
            }
            Pending::Forgot => {
                self.notice("Approvals for this folder are forgotten. Typic will ask again.");
                Vec::new()
            }
            Pending::Search => {
                if let Some(result) = result.and_then(|v| {
                    serde_json::from_value::<typic_protocol::wire::SearchResult>(v).ok()
                }) {
                    if let Some(Overlay::Search(picker)) = &mut self.overlay {
                        let items = result
                            .hits
                            .into_iter()
                            .map(|hit| {
                                let label = hit
                                    .title
                                    .clone()
                                    .unwrap_or_else(|| format::tilde(&hit.workspace));
                                (label, hit)
                            })
                            .collect();
                        picker.set_items(items);
                    }
                }
                Vec::new()
            }
            Pending::OpenFound => {
                match result.and_then(|v| serde_json::from_value::<SessionResult>(v).ok()) {
                    Some(reply) if reply.session.id != self.info.id => {
                        vec![Effect::Open(reply.session)]
                    }
                    _ => Vec::new(),
                }
            }
            Pending::Undo => {
                let restored = result.and_then(|v| {
                    serde_json::from_value::<typic_protocol::wire::UndoResult>(v).ok()
                });
                let note = match restored.and_then(|r| r.path) {
                    Some(path) => format!("Took back the last change to {path}."),
                    None => "There is no file change to take back.".to_owned(),
                };
                self.notice(&note);
                Vec::new()
            }
            Pending::Rename => {
                if let Some(reply) =
                    result.and_then(|v| serde_json::from_value::<SessionResult>(v).ok())
                {
                    self.info = reply.session;
                    self.notice("Renamed the chat.");
                }
                Vec::new()
            }
            Pending::Mode => {
                if let Some(reply) =
                    result.and_then(|v| serde_json::from_value::<SessionResult>(v).ok())
                {
                    let mode = reply.session.mode.clone();
                    self.info = reply.session;
                    self.notice(&format!("Mode: {mode}."));
                }
                Vec::new()
            }
            Pending::ModelSwitch => {
                if let Some(reply) =
                    result.and_then(|v| serde_json::from_value::<SessionResult>(v).ok())
                {
                    self.info = reply.session;
                    self.notice("Switched the model; the conversation was kept.");
                }
                Vec::new()
            }
            Pending::Compact => {
                self.notice("Compacted the conversation; older turns are now a summary.");
                Vec::new()
            }
            Pending::Diff => {
                if let Some(reply) = result.and_then(|v| {
                    serde_json::from_value::<typic_protocol::wire::DiffResult>(v).ok()
                }) {
                    self.overlay = Some(Overlay::Diff(reply.diff));
                }
                Vec::new()
            }
            Pending::Rules => {
                if let Some(reply) = result.and_then(|v| {
                    serde_json::from_value::<typic_protocol::wire::RulesResult>(v).ok()
                }) {
                    let body = if reply.rules.is_empty() {
                        "No ordered rules. The capability defaults apply.".to_owned()
                    } else {
                        reply
                            .rules
                            .iter()
                            .map(|rule| {
                                format!(
                                    "{} on {} → {}",
                                    rule["action"].as_str().unwrap_or("?"),
                                    rule["resource"].as_str().unwrap_or("*"),
                                    rule["effect"].as_str().unwrap_or("?")
                                )
                            })
                            .collect::<Vec<_>>()
                            .join("\n")
                    };
                    self.overlay = Some(Overlay::Text {
                        title: "permission rules".into(),
                        body,
                    });
                }
                Vec::new()
            }
            Pending::Audit => {
                if let Some(reply) = result.and_then(|v| {
                    serde_json::from_value::<typic_protocol::wire::AuditResult>(v).ok()
                }) {
                    let body = if reply.records.is_empty() {
                        "No records for this chat yet.".to_owned()
                    } else {
                        reply
                            .records
                            .iter()
                            .map(|record| {
                                format!(
                                    "{}  {}  {}  {}",
                                    record["at_ms"].as_u64().unwrap_or(0),
                                    record["kind"].as_str().unwrap_or("?"),
                                    record["tool"].as_str().unwrap_or(""),
                                    record["allowed"]
                                        .as_bool()
                                        .map(|allowed| if allowed { "allowed" } else { "denied" })
                                        .unwrap_or("")
                                )
                                .trim_end()
                                .to_owned()
                            })
                            .collect::<Vec<_>>()
                            .join("\n")
                    };
                    self.overlay = Some(Overlay::Text {
                        title: "audit".into(),
                        body,
                    });
                }
                Vec::new()
            }
            Pending::Redo => {
                if let Some(reply) = result.and_then(|v| {
                    serde_json::from_value::<typic_protocol::wire::RedoResult>(v).ok()
                }) {
                    self.notice(&format!(
                        "Redid {} message(s){}.",
                        reply.restored_messages,
                        if reply.files.is_empty() {
                            String::new()
                        } else {
                            format!(" and restored {}", reply.files.join(", "))
                        }
                    ));
                    self.history_buffer.clear();
                    self.loading = true;
                    return vec![Effect::Send(
                        Request::GetHistory {
                            session_id: self.info.id.clone(),
                            offset: 0,
                            limit: None,
                        },
                        Pending::History,
                    )];
                }
                Vec::new()
            }
            Pending::Rewind => {
                if let Some(reply) = result.and_then(|v| {
                    serde_json::from_value::<typic_protocol::wire::RewindResult>(v).ok()
                }) {
                    let files = if reply.files.is_empty() {
                        String::new()
                    } else {
                        format!(" and restored {}", reply.files.join(", "))
                    };
                    self.notice(&format!("Rewound to message {}{files}.", reply.to_message));
                    self.history_buffer.clear();
                    self.loading = true;
                    return vec![Effect::Send(
                        Request::GetHistory {
                            session_id: self.info.id.clone(),
                            offset: 0,
                            limit: None,
                        },
                        Pending::History,
                    )];
                }
                Vec::new()
            }
        }
    }

    fn run_action(&mut self, action: &str) -> Vec<Effect> {
        if matches!(action, "palette" | "help" | "sessions" | "model" | "new") {
            self.suggestions.clear();
        }
        match action {
            "palette" => {
                self.overlay = Some(Overlay::Palette(palette()));
                Vec::new()
            }
            "help" => {
                self.overlay = Some(Overlay::Help);
                Vec::new()
            }
            "verbose" => {
                self.verbose = !self.verbose;
                Vec::new()
            }
            "expand" => {
                self.expand_all();
                Vec::new()
            }
            "sessions" => self.open_sessions(),
            "mode" => {
                let next = match self.info.mode.as_str() {
                    "build" => "plan",
                    "plan" => "review",
                    _ => "build",
                };
                self.set_mode(next)
            }
            "editor" => {
                self.edit_request = Some(self.input.text().to_owned());
                Vec::new()
            }
            "new" => self.command("new"),
            "model" => self.command("model"),
            _ => Vec::new(),
        }
    }

    fn on_main_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        if !self.suggestions.is_empty() {
            match key.code {
                KeyCode::Up => {
                    self.suggestion_index = self.suggestion_index.saturating_sub(1);
                    return Vec::new();
                }
                KeyCode::Down => {
                    if self.suggestion_index + 1 < self.suggestions.len() {
                        self.suggestion_index += 1;
                    }
                    return Vec::new();
                }
                KeyCode::Tab => {
                    if let Some(suggestion) = self.suggestions.get(self.suggestion_index) {
                        self.input.set(&format!("/{} ", suggestion.word));
                    }
                    self.suggestions.clear();
                    return Vec::new();
                }
                KeyCode::Esc => {
                    self.suggestions.clear();
                    return Vec::new();
                }
                _ => {}
            }
        }
        if let Some(action) = self.keys.action(key).map(str::to_owned) {
            return self.run_action(&action);
        }
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        if key.code == KeyCode::Char('@')
            && key.modifiers.is_empty()
            && self
                .input
                .text()
                .chars()
                .next_back()
                .is_none_or(char::is_whitespace)
        {
            let files = workspace_files(&self.info.workspace);
            if !files.is_empty() {
                self.overlay = Some(Overlay::Files(Picker::new(
                    files.into_iter().map(|path| (path.clone(), path)).collect(),
                )));
                return Vec::new();
            }
        }
        match key.code {
            KeyCode::Char('c') if control => {
                if self.busy {
                    return self.stop();
                }
                vec![Effect::Quit]
            }
            KeyCode::Esc => {
                if self.busy {
                    self.stop()
                } else {
                    Vec::new()
                }
            }
            KeyCode::F(1) => {
                self.overlay = Some(Overlay::Help);
                Vec::new()
            }
            KeyCode::F(2) => {
                self.verbose = !self.verbose;
                Vec::new()
            }
            KeyCode::Char('g') if control => {
                self.edit_request = Some(self.input.text().to_owned());
                Vec::new()
            }
            KeyCode::Char('k') if control => {
                self.overlay = Some(Overlay::Palette(palette()));
                Vec::new()
            }
            KeyCode::Char('t') if control => {
                self.expand_all();
                Vec::new()
            }
            KeyCode::Char('o') if control => self.open_sessions(),
            KeyCode::PageUp => {
                self.scroll = self.scroll.saturating_add(10).min(self.max_scroll.get());
                Vec::new()
            }
            KeyCode::PageDown => {
                self.scroll = self.scroll.saturating_sub(10).min(self.max_scroll.get());
                Vec::new()
            }
            KeyCode::End if control => {
                self.scroll = 0;
                Vec::new()
            }
            KeyCode::Enter if control || alt || key.modifiers.contains(KeyModifiers::SHIFT) => {
                self.input.newline();
                Vec::new()
            }
            KeyCode::Enter => self.submit(),
            KeyCode::Char('j') if control => {
                self.input.newline();
                Vec::new()
            }
            KeyCode::Up if !self.input.text().contains('\n') => {
                self.recall_older();
                Vec::new()
            }
            KeyCode::Down if !self.input.text().contains('\n') => {
                self.recall_newer();
                Vec::new()
            }
            _ => {
                edit(&mut self.input, key);
                self.refresh_suggestions();
                Vec::new()
            }
        }
    }

    /// Recomputes the slash-command list from the first token of the input.
    fn refresh_suggestions(&mut self) {
        let text = self.input.text();
        let Some(query) = text.strip_prefix('/') else {
            self.suggestions.clear();
            return;
        };
        if query.contains('\n') {
            self.suggestions.clear();
            return;
        }
        let query = query.to_ascii_lowercase();
        let mut suggestions: Vec<Suggestion> = SUGGESTIONS
            .iter()
            .filter(|(word, _)| word.starts_with(&query))
            .map(|(word, detail)| Suggestion {
                word: (*word).to_owned(),
                detail: (*detail).to_owned(),
            })
            .collect();
        for command in &self.custom_commands {
            if command.word.to_ascii_lowercase().starts_with(&query)
                && !suggestions.iter().any(|item| item.word == command.word)
            {
                suggestions.push(command.clone());
            }
        }
        if suggestions.is_empty() {
            self.suggestions.clear();
            self.suggestion_index = 0;
        } else {
            self.suggestions = suggestions;
            self.suggestion_index = self
                .suggestion_index
                .min(self.suggestions.len().saturating_sub(1));
        }
    }

    fn on_asked_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        // A modified key is not an answer. In particular Ctrl+A is a common "home" reflex and
        // must never mean "allow and remember".
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
        {
            return Vec::new();
        }
        let answer = match key.code {
            KeyCode::Char('y' | 'Y') => (true, false),
            KeyCode::Char('a' | 'A') => (true, true),
            KeyCode::Char('n' | 'N') | KeyCode::Esc | KeyCode::Enter => (false, false),
            _ => return Vec::new(),
        };
        let Some(asked) = self.asked.take() else {
            return Vec::new();
        };
        let (allow, remember) = answer;
        for entry in self.entries.iter_mut().rev() {
            if let Entry::Decision { answer, .. } = entry {
                if answer.is_none() {
                    *answer = Some(allow);
                    break;
                }
            }
        }
        vec![Effect::Send(
            Request::PermissionReply {
                session_id: self.info.id.clone(),
                request_id: asked.request_id,
                allow,
                remember,
            },
            Pending::Quiet,
        )]
    }

    fn on_overlay_key(
        &mut self,
        overlay: Overlay,
        key: KeyEvent,
    ) -> (Option<Overlay>, Vec<Effect>) {
        match overlay {
            Overlay::Help | Overlay::Stats | Overlay::Diff(_) | Overlay::Text { .. } => {
                (None, Vec::new())
            }
            Overlay::Files(mut picker) => match key.code {
                KeyCode::Esc => (None, Vec::new()),
                KeyCode::Up => {
                    picker.move_by(-1);
                    (Some(Overlay::Files(picker)), Vec::new())
                }
                KeyCode::Down => {
                    picker.move_by(1);
                    (Some(Overlay::Files(picker)), Vec::new())
                }
                KeyCode::Enter => {
                    if let Some((_, path)) = picker.selected() {
                        let lower = path.to_ascii_lowercase();
                        let supported = [".png", ".jpg", ".jpeg", ".gif", ".webp", ".pdf"]
                            .iter()
                            .any(|ext| lower.ends_with(ext));
                        if supported {
                            self.pending_attachments
                                .push(WireAttachment { path: path.clone() });
                            self.notice(&format!("Attached {path}."));
                        }
                        self.input.insert_str(&format!("@{path} "));
                    }
                    (None, Vec::new())
                }
                KeyCode::Backspace => {
                    picker.backspace();
                    (Some(Overlay::Files(picker)), Vec::new())
                }
                KeyCode::Char(c) => {
                    picker.type_char(c);
                    (Some(Overlay::Files(picker)), Vec::new())
                }
                _ => (Some(Overlay::Files(picker)), Vec::new()),
            },
            Overlay::Search(mut picker) => match key.code {
                KeyCode::Esc => (None, Vec::new()),
                KeyCode::Up => {
                    picker.move_by(-1);
                    (Some(Overlay::Search(picker)), Vec::new())
                }
                KeyCode::Down => {
                    picker.move_by(1);
                    (Some(Overlay::Search(picker)), Vec::new())
                }
                KeyCode::Enter => {
                    let query = self.search_input.text().trim().to_owned();
                    if !query.is_empty() && self.searched.as_deref() != Some(query.as_str()) {
                        self.searched = Some(query.clone());
                        let effect = Effect::Send(Request::SearchChats { query }, Pending::Search);
                        (Some(Overlay::Search(picker)), vec![effect])
                    } else if let Some((_, hit)) = picker.selected() {
                        let effect = Effect::Send(
                            Request::GetSession {
                                session_id: hit.session_id.clone(),
                            },
                            Pending::OpenFound,
                        );
                        (None, vec![effect])
                    } else {
                        (Some(Overlay::Search(picker)), Vec::new())
                    }
                }
                _ => {
                    edit(&mut self.search_input, key);
                    (Some(Overlay::Search(picker)), Vec::new())
                }
            },
            Overlay::Palette(mut picker) => match key.code {
                KeyCode::Esc => (None, Vec::new()),
                KeyCode::Up => {
                    picker.move_by(-1);
                    (Some(Overlay::Palette(picker)), Vec::new())
                }
                KeyCode::Down => {
                    picker.move_by(1);
                    (Some(Overlay::Palette(picker)), Vec::new())
                }
                KeyCode::Enter => match picker.selected().map(|(_, item)| item.word) {
                    Some(word) => {
                        // A command may open a dialog of its own, which then replaces this one.
                        let effects = self.command(word);
                        (self.overlay.take(), effects)
                    }
                    None => (Some(Overlay::Palette(picker)), Vec::new()),
                },
                KeyCode::Backspace => {
                    picker.backspace();
                    (Some(Overlay::Palette(picker)), Vec::new())
                }
                KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                    picker.type_char(c);
                    (Some(Overlay::Palette(picker)), Vec::new())
                }
                _ => (Some(Overlay::Palette(picker)), Vec::new()),
            },
            Overlay::Delete(info) => match key.code {
                KeyCode::Char('y' | 'Y')
                    if !key.modifiers.intersects(
                        KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER,
                    ) =>
                {
                    (
                        None,
                        vec![Effect::Send(
                            Request::DeleteSession {
                                session_id: info.id,
                            },
                            Pending::Delete,
                        )],
                    )
                }
                _ => (None, Vec::new()),
            },
            Overlay::Sessions(mut picker) => {
                let control = key.modifiers.contains(KeyModifiers::CONTROL);
                match key.code {
                    KeyCode::Esc => (None, Vec::new()),
                    KeyCode::Up => {
                        picker.move_by(-1);
                        (Some(Overlay::Sessions(picker)), Vec::new())
                    }
                    KeyCode::Down => {
                        picker.move_by(1);
                        (Some(Overlay::Sessions(picker)), Vec::new())
                    }
                    KeyCode::PageUp => {
                        picker.move_by(-8);
                        (Some(Overlay::Sessions(picker)), Vec::new())
                    }
                    KeyCode::PageDown => {
                        picker.move_by(8);
                        (Some(Overlay::Sessions(picker)), Vec::new())
                    }
                    KeyCode::Enter => match picker.selected().map(|(_, s)| s.clone()) {
                        Some(info) if info.id != self.info.id => (None, vec![Effect::Open(info)]),
                        Some(_) => (None, Vec::new()),
                        None => (Some(Overlay::Sessions(picker)), Vec::new()),
                    },
                    KeyCode::Char('d') if control => {
                        match picker.selected().map(|(_, s)| s.clone()) {
                            Some(info) if info.id == self.info.id => {
                                self.entries.push(Entry::Notice(
                                    "You can't delete the chat you are in.".to_owned(),
                                ));
                                (Some(Overlay::Sessions(picker)), Vec::new())
                            }
                            Some(info) => (Some(Overlay::Delete(info)), Vec::new()),
                            None => (Some(Overlay::Sessions(picker)), Vec::new()),
                        }
                    }
                    KeyCode::Tab => {
                        self.sessions_here = !self.sessions_here;
                        let folder = self.sessions_here.then_some(self.info.workspace.as_str());
                        picker.set_items(session_items(&self.session_list, folder));
                        (Some(Overlay::Sessions(picker)), Vec::new())
                    }
                    KeyCode::Backspace => {
                        picker.backspace();
                        (Some(Overlay::Sessions(picker)), Vec::new())
                    }
                    KeyCode::Char(c) if !control => {
                        picker.type_char(c);
                        (Some(Overlay::Sessions(picker)), Vec::new())
                    }
                    _ => (Some(Overlay::Sessions(picker)), Vec::new()),
                }
            }
        }
    }

    fn submit(&mut self) -> Vec<Effect> {
        if self.loading {
            self.notice("The earlier conversation is still loading. Wait a moment, then send.");
            return Vec::new();
        }
        let text = self.input.text().trim().to_owned();
        self.input.clear();
        self.suggestions.clear();
        self.recall = None;
        if text.is_empty() {
            return Vec::new();
        }
        if let Some(command) = text.strip_prefix('/') {
            return self.command(command.trim());
        }
        if self.sent.last() != Some(&text) {
            self.sent.push(text.clone());
        }
        self.scroll = 0;
        let attachments = std::mem::take(&mut self.pending_attachments);
        if self.busy {
            self.queued.push_back(Queued {
                text: text.clone(),
                attachments,
            });
            self.entries.push(Entry::User { text, queued: true });
            return Vec::new();
        }
        self.entries.push(Entry::User {
            text: text.clone(),
            queued: false,
        });
        self.busy = true;
        vec![Effect::Send(
            Request::SendMessage {
                session_id: self.info.id.clone(),
                text,
                attachments,
            },
            Pending::Send,
        )]
    }

    fn command(&mut self, command: &str) -> Vec<Effect> {
        let word = command.split_whitespace().next().unwrap_or("");
        match word {
            "search" => {
                self.search_input = TextInput::default();
                self.searched = None;
                self.overlay = Some(Overlay::Search(Picker::new(Vec::new())));
                Vec::new()
            }
            "network" => self.network_command(command.split_whitespace().nth(1)),
            "forget" => vec![Effect::Send(
                Request::ForgetApprovals {
                    session_id: self.info.id.clone(),
                },
                Pending::Forgot,
            )],
            "undo" => vec![Effect::Send(
                Request::Undo {
                    session_id: self.info.id.clone(),
                },
                Pending::Undo,
            )],
            "diff" => vec![Effect::Send(
                Request::Diff {
                    session_id: self.info.id.clone(),
                },
                Pending::Diff,
            )],
            "rules" => vec![Effect::Send(Request::Rules, Pending::Rules)],
            "audit" => vec![Effect::Send(
                Request::Audit {
                    session_id: self.info.id.clone(),
                    limit: None,
                },
                Pending::Audit,
            )],
            "compact" => vec![Effect::Send(
                Request::CompactSession {
                    session_id: self.info.id.clone(),
                },
                Pending::Compact,
            )],
            "status" => {
                let window = self
                    .info
                    .context_window
                    .map(|window| format!("{window} tokens"))
                    .unwrap_or_else(|| "unknown".to_owned());
                let cost = self
                    .cost_usd()
                    .map(|cost| format!("${cost:.4}"))
                    .unwrap_or_else(|| "unknown".to_owned());
                self.notice(&format!(
                    "{} · {} · {} mode · context {window} · cost {cost} · chat {}",
                    self.info.provider, self.info.model, self.info.mode, self.info.id
                ));
                Vec::new()
            }
            "context" => {
                let used = self
                    .last_input
                    .map(|tokens| format!("{tokens} tokens last sent"))
                    .unwrap_or_else(|| "nothing sent yet".to_owned());
                let window = self
                    .info
                    .context_window
                    .map(|window| format!("{window} token window"))
                    .unwrap_or_else(|| "window unknown".to_owned());
                self.notice(&format!(
                    "{used} · {window} · {} plan step(s). Project instructions load from AGENTS.md, TYPIC.md or CLAUDE.md.",
                    self.plan.len()
                ));
                Vec::new()
            }
            "init" => {
                if self.busy {
                    self.notice("Wait for the reply to finish, or press Esc to stop it.");
                    return Vec::new();
                }
                let prompt = "Inspect this repository and create or update a concise AGENTS.md at the root. Include the build command, test command, formatting/lint command, architecture in a few lines, and any project conventions an agent must know. Keep it under 80 lines. Do not invent commands: verify them from the repository. Write the file with the write_file tool.".to_owned();
                self.entries.push(Entry::User {
                    text: prompt.clone(),
                    queued: false,
                });
                self.busy = true;
                vec![Effect::Send(
                    Request::SendMessage {
                        session_id: self.info.id.clone(),
                        text: prompt,
                        attachments: Vec::new(),
                    },
                    Pending::Send,
                )]
            }
            "review" => {
                if self.busy {
                    self.notice("Wait for the reply to finish, or press Esc to stop it.");
                    return Vec::new();
                }
                let prompt = "Review the current uncommitted changes. Run `git diff` to see them, then report findings in severity order with file and line references. Do not edit files.".to_owned();
                self.entries.push(Entry::User {
                    text: prompt.clone(),
                    queued: false,
                });
                self.busy = true;
                vec![Effect::Send(
                    Request::SendMessage {
                        session_id: self.info.id.clone(),
                        text: prompt,
                        attachments: Vec::new(),
                    },
                    Pending::Send,
                )]
            }
            "redo" => {
                if self.busy {
                    self.notice("Wait for the reply to finish, or press Esc to stop it.");
                    return Vec::new();
                }
                vec![Effect::Send(
                    Request::RedoSession {
                        session_id: self.info.id.clone(),
                    },
                    Pending::Redo,
                )]
            }
            "rewind" => {
                if self.busy {
                    self.notice("Wait for the reply to finish, or press Esc to stop it.");
                    return Vec::new();
                }
                vec![Effect::Send(
                    Request::RewindSession {
                        session_id: self.info.id.clone(),
                        message_index: None,
                        files: true,
                    },
                    Pending::Rewind,
                )]
            }
            "verbose" | "v" => {
                self.verbose = !self.verbose;
                Vec::new()
            }
            "expand" => {
                self.expand_all();
                Vec::new()
            }
            "export" => {
                self.export();
                Vec::new()
            }
            "copy" => self.copy_reply(),
            "stats" => {
                self.overlay = Some(Overlay::Stats);
                Vec::new()
            }
            "help" | "h" => {
                self.overlay = Some(Overlay::Help);
                Vec::new()
            }
            "new" => {
                if self.busy {
                    self.notice("Wait for the reply to finish, or press Esc to stop it.");
                    return Vec::new();
                }
                vec![Effect::Send(
                    Request::CreateSession {
                        title: None,
                        provider: Some(self.info.provider.clone()),
                        model: Some(self.info.model.clone()),
                        workspace: Some(self.info.workspace.clone()),
                    },
                    Pending::NewChat,
                )]
            }
            "plan" | "build" => self.set_mode(word),
            "mode" => {
                let next = match self.info.mode.as_str() {
                    "build" => "plan",
                    "plan" => "review",
                    _ => "build",
                };
                self.set_mode(next)
            }
            "fork" => {
                if self.busy {
                    self.notice("Wait for the reply to finish, or press Esc to stop it.");
                    return Vec::new();
                }
                vec![Effect::Send(
                    Request::ForkSession {
                        session_id: self.info.id.clone(),
                        title: None,
                    },
                    Pending::Fork,
                )]
            }
            "rename" => {
                let title = command["rename".len()..].trim();
                if title.is_empty() {
                    self.notice("Use /rename followed by the new chat name.");
                    return Vec::new();
                }
                vec![Effect::Send(
                    Request::RenameSession {
                        session_id: self.info.id.clone(),
                        title: title.to_owned(),
                    },
                    Pending::Rename,
                )]
            }
            "model" | "switch" => {
                if self.busy {
                    self.notice("Wait for the reply to finish, or press Esc to stop it.");
                    return Vec::new();
                }
                vec![Effect::OpenSetup]
            }
            "resume" | "chats" | "sessions" => self.open_sessions(),
            "stop" | "cancel" => self.stop(),
            "quit" | "exit" => vec![Effect::Quit],
            other => {
                let user = crate::settings::path()
                    .parent()
                    .map(std::path::Path::to_path_buf);
                if let Some(found) = crate::custom::find(
                    std::path::Path::new(&self.info.workspace),
                    user.as_deref(),
                    other,
                ) {
                    let rest = command[word.len()..].trim();
                    let prompt = crate::custom::expand(&found.template, rest);
                    self.scroll = 0;
                    if self.busy {
                        self.queued.push_back(Queued {
                            text: prompt.clone(),
                            attachments: Vec::new(),
                        });
                        self.entries.push(Entry::User {
                            text: prompt,
                            queued: true,
                        });
                        return Vec::new();
                    }
                    self.entries.push(Entry::User {
                        text: prompt.clone(),
                        queued: false,
                    });
                    self.busy = true;
                    return vec![Effect::Send(
                        Request::SendMessage {
                            session_id: self.info.id.clone(),
                            text: prompt,
                            attachments: Vec::new(),
                        },
                        Pending::Send,
                    )];
                }
                self.notice(&format!(
                    "There is no /{other}. Press F1 to see what is available."
                ));
                Vec::new()
            }
        }
    }

    /// `/plan`, `/build` and `/review` change what the agent may do.
    fn set_mode(&mut self, mode: &str) -> Vec<Effect> {
        if self.busy {
            self.notice("Wait for the reply to finish, or press Esc to stop it.");
            return Vec::new();
        }
        if !matches!(mode, "build" | "plan" | "review") {
            self.notice("The mode is build, plan or review.");
            return Vec::new();
        }
        if self.info.mode == mode {
            self.notice(&format!("Already in {mode} mode."));
            return Vec::new();
        }
        vec![Effect::Send(
            Request::SetSessionMode {
                session_id: self.info.id.clone(),
                mode: mode.to_owned(),
            },
            Pending::Mode,
        )]
    }

    /// `/network` shows what commands may reach; `/network off|trusted|full` changes it.
    fn network_command(&mut self, mode: Option<&str>) -> Vec<Effect> {
        match mode {
            None => {
                let current = match self.sandbox.as_deref() {
                    Some(s) if s.contains("network full") => "the whole network",
                    Some(s) if s.contains("network trusted") => "only the trusted hosts",
                    Some(s) if s.contains("network off") => "nothing: no network",
                    _ => "nothing: commands are off",
                };
                self.notice(&format!(
                    "Commands may reach {current}. Change it with /network off, /network trusted or /network full."
                ));
                Vec::new()
            }
            Some(mode) if matches!(mode, "off" | "trusted" | "full") => vec![Effect::Send(
                Request::SetNetwork {
                    mode: mode.to_owned(),
                },
                Pending::Network,
            )],
            Some(other) => {
                self.notice(&format!(
                    "The network mode is off, trusted or full, not \"{other}\"."
                ));
                Vec::new()
            }
        }
    }

    /// Brings back the previous message the user sent (Up).
    fn recall_older(&mut self) {
        if self.sent.is_empty() {
            return;
        }
        let index = match self.recall {
            None => self.sent.len() - 1,
            Some(0) => 0,
            Some(current) => current - 1,
        };
        self.recall = Some(index);
        self.input.set(&self.sent[index]);
    }

    /// Moves forward through recalled messages, and clears the box past the newest (Down).
    fn recall_newer(&mut self) {
        match self.recall {
            None => {}
            Some(current) if current + 1 < self.sent.len() => {
                self.recall = Some(current + 1);
                self.input.set(&self.sent[current + 1]);
            }
            Some(_) => {
                self.recall = None;
                self.input.clear();
            }
        }
    }

    /// Puts the last answer on the clipboard, through the terminal.
    fn copy_reply(&mut self) -> Vec<Effect> {
        let reply = self.entries.iter().rev().find_map(|entry| match entry {
            Entry::Assistant { text, .. } if !text.trim().is_empty() => Some(text.clone()),
            _ => None,
        });
        match reply {
            Some(text) => {
                let fitted = clipboard::fit(&text);
                let note = if fitted.len() < text.len() {
                    format!(
                        "Copied the start of the reply: the clipboard takes at most {} bytes.",
                        clipboard::LIMIT
                    )
                } else {
                    "Copied the last reply to the clipboard.".to_owned()
                };
                self.notice(&note);
                vec![Effect::Copy(fitted.to_owned())]
            }
            None => {
                self.notice("There is no reply to copy yet.");
                Vec::new()
            }
        }
    }

    fn open_sessions(&mut self) -> Vec<Effect> {
        self.suggestions.clear();
        if self.busy {
            self.notice(
                "Wait for the reply to finish, or press Ctrl+C to stop it, before switching chats.",
            );
            return Vec::new();
        }
        self.overlay = Some(Overlay::Sessions(Picker::new(Vec::new())));
        vec![Effect::Send(Request::ListSessions, Pending::Sessions)]
    }

    fn stop(&mut self) -> Vec<Effect> {
        if !self.busy {
            self.notice("Nothing is running.");
            return Vec::new();
        }
        self.status = Some("Stopping…".to_owned());
        vec![Effect::Send(
            Request::Cancel {
                session_id: self.info.id.clone(),
            },
            Pending::Cancel,
        )]
    }

    fn notice(&mut self, text: &str) {
        self.entries.push(Entry::Notice(text.to_owned()));
    }

    /// Mouse input: the wheel scrolls, and a click opens or folds the block under it.
    pub fn on_mouse(&mut self, mouse: MouseEvent) {
        match mouse.kind {
            MouseEventKind::ScrollUp => {
                self.scroll = self.scroll.saturating_add(3).min(self.max_scroll.get())
            }
            MouseEventKind::ScrollDown => {
                self.scroll = self.scroll.saturating_sub(3).min(self.max_scroll.get())
            }
            MouseEventKind::Down(MouseButton::Left) => self.click(mouse.column, mouse.row),
            _ => {}
        }
    }

    /// Opens or folds the block whose header is on the given screen cell, if there is one.
    pub fn click(&mut self, column: u16, row: u16) {
        let area = self.view_area.get();
        let inside =
            column >= area.x && column < area.right() && row >= area.y && row < area.bottom();
        if !inside {
            return;
        }
        let line = self.view_top.get() + usize::from(row - area.y);
        let target = self
            .toggles
            .borrow()
            .iter()
            .find(|t| t.line == line)
            .copied();
        if let Some(target) = target {
            let key = (target.entry, target.block);
            if !self.expanded.remove(&key) {
                self.expanded.insert(key);
            }
        }
    }

    /// Opens every block on screen, or folds them all when they are open already.
    pub fn expand_all(&mut self) {
        let toggles = self.toggles.borrow().clone();
        let all_open = !toggles.is_empty()
            && toggles
                .iter()
                .all(|t| self.expanded.contains(&(t.entry, t.block)));
        for toggle in toggles {
            let key = (toggle.entry, toggle.block);
            if all_open {
                self.expanded.remove(&key);
            } else {
                self.expanded.insert(key);
            }
        }
    }

    /// Writes the whole conversation as markdown into the state folder, readable by its owner
    /// only, because it can contain anything the chat has seen.
    fn export(&mut self) {
        let text = self.transcript_markdown();
        let folder = typic_protocol::paths::state_dir().join("exports");
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let path = folder.join(format!("{}-{stamp}.md", self.info.id));
        let result = std::fs::create_dir_all(&folder)
            .and_then(|()| {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700))?;
                }
                Ok(())
            })
            .and_then(|()| write_private(&path, &text));
        let message = match result {
            Ok(()) => format!("Exported to {}", format::tilde(&path.display().to_string())),
            Err(error) => format!("Could not export the chat: {error}"),
        };
        self.notice(&message);
    }

    fn transcript_markdown(&self) -> String {
        let mut out = format!(
            "# Typic chat {}\n\nFolder: {}\n\n",
            self.info.id, self.info.workspace
        );
        for entry in &self.entries {
            match entry {
                Entry::User { text, .. } => out.push_str(&format!("## You\n\n{text}\n\n")),
                Entry::Assistant {
                    text,
                    reasoning,
                    stats,
                    ..
                } => {
                    if !reasoning.trim().is_empty() {
                        out.push_str("Reasoning:\n\n");
                        for line in reasoning.lines() {
                            out.push_str("> ");
                            out.push_str(line);
                            out.push('\n');
                        }
                        out.push('\n');
                    }
                    if !text.trim().is_empty() {
                        out.push_str(&format!("## Typic\n\n{text}\n\n"));
                    }
                    if let Some(stats) = stats {
                        let summary = stats_summary(stats, self.info.context_window);
                        out.push_str(&format!("_{summary}_\n\n"));
                    }
                }
                Entry::Tool {
                    name,
                    arguments,
                    state,
                    output,
                    ..
                } => {
                    out.push_str(&format!("### Tool `{name}` {}\n\n", tool_label(state)));
                    out.push_str(&fenced(arguments));
                    if !output.trim().is_empty() {
                        out.push_str("\nOutput:\n\n");
                        out.push_str(&fenced(output));
                    }
                    out.push('\n');
                }
                Entry::Decision { what, answer, .. } => {
                    let outcome = match answer {
                        None => "waiting",
                        Some(true) => "allowed",
                        Some(false) => "denied",
                    };
                    out.push_str(&format!("- Permission ({outcome}): {what}\n"));
                }
                Entry::Notice(text) => out.push_str(&format!("> {text}\n\n")),
                Entry::Error(text) => out.push_str(&format!("> **error:** {text}\n\n")),
            }
        }
        // The export is a file, but it is often read later with `cat` or a pager. Do not let
        // model or tool output turn that into a second terminal injection path.
        crate::format::clean_terminal(&out)
    }

    fn append_text(&mut self, delta: &str) {
        if delta.is_empty() {
            return;
        }
        if let Some(Entry::Assistant {
            text,
            finished: false,
            ..
        }) = self.entries.last_mut()
        {
            text.push_str(delta);
        } else {
            self.entries.push(Entry::Assistant {
                text: delta.to_owned(),
                reasoning: String::new(),
                finished: false,
                stats: None,
            });
        }
    }

    fn append_reasoning(&mut self, delta: &str) {
        if delta.is_empty() {
            return;
        }
        if let Some(Entry::Assistant {
            reasoning,
            finished: false,
            ..
        }) = self.entries.last_mut()
        {
            reasoning.push_str(delta);
        } else {
            self.entries.push(Entry::Assistant {
                text: String::new(),
                reasoning: delta.to_owned(),
                finished: false,
                stats: None,
            });
        }
    }

    /// Attaches a response's timing to its entry. A response that only asked for tools has no
    /// text of its own, so it gets an entry that shows just the footer.
    fn attach_stats(&mut self, stats: ModelStats) {
        if let Some(Entry::Assistant {
            stats: slot @ None, ..
        }) = self.entries.last_mut()
        {
            *slot = Some(stats);
            return;
        }
        self.entries.push(Entry::Assistant {
            text: String::new(),
            reasoning: String::new(),
            finished: true,
            stats: Some(stats),
        });
    }

    fn finish_reply(&mut self) {
        if let Some(Entry::Assistant { finished, .. }) = self.entries.last_mut() {
            *finished = true;
        }
    }

    fn finish_turn(&mut self, outcome: &str, message: Option<String>) -> Vec<Effect> {
        self.finish_reply();
        self.busy = false;
        self.asked = None;
        self.status = None;
        match outcome {
            "completed" => {}
            "cancelled" => self.notice("Stopped."),
            "max_iterations" => self.notice(
                "Typic stopped because the task needed more steps than allowed. Ask it to carry on.",
            ),
            _ => self
                .entries
                .push(Entry::Error(explain_failure(message.as_deref().unwrap_or("")))),
        }
        match self.queued.pop_front() {
            Some(item) => {
                self.unqueue(&item.text);
                self.busy = true;
                vec![Effect::Send(
                    Request::SendMessage {
                        session_id: self.info.id.clone(),
                        text: item.text,
                        attachments: item.attachments,
                    },
                    Pending::Send,
                )]
            }
            None => Vec::new(),
        }
    }

    fn unqueue(&mut self, text: &str) {
        for entry in self.entries.iter_mut() {
            if let Entry::User { text: t, queued } = entry {
                if *queued && t == text {
                    *queued = false;
                    break;
                }
            }
        }
    }

    fn on_history_page(&mut self, result: Option<serde_json::Value>) -> Vec<Effect> {
        let Some(page) = result.and_then(|v| serde_json::from_value::<HistoryResult>(v).ok())
        else {
            self.loading = false;
            return self.replay_buffered();
        };
        if page.session_id != self.info.id {
            // A late page from a chat that is no longer on screen.
            return Vec::new();
        }
        self.history_buffer.extend(page.messages);
        if let Some(next) = page.next_offset {
            if next <= page.offset {
                self.loading = false;
                self.notice("The chat history stopped making progress, so it was left as it was.");
                return self.replay_buffered();
            }
            return vec![Effect::Send(
                Request::GetHistory {
                    session_id: self.info.id.clone(),
                    offset: next,
                    limit: None,
                },
                Pending::History,
            )];
        }
        let messages = std::mem::take(&mut self.history_buffer);
        self.entries = history_entries(&messages);
        if let Some(stats) = self.entries.iter().rev().find_map(|entry| match entry {
            Entry::Assistant {
                stats: Some(stats), ..
            } => Some(stats),
            _ => None,
        }) {
            self.last_input = Some(stats.input_tokens);
        }
        // The fingerprint is made from lengths and states; a replaced history can have the
        // same shape but different text, so the old layout must not be reused.
        *self.layout_cache.borrow_mut() = None;
        self.loading = false;
        self.replay_buffered()
    }

    fn replay_buffered(&mut self) -> Vec<Effect> {
        let events = std::mem::take(&mut self.buffered_events);
        let mut effects = Vec::new();
        for event in events {
            effects.extend(self.on_event(event));
        }
        effects
    }
}

/// Turns stored messages into transcript entries, matching each tool call with its result.
pub fn history_entries(messages: &[WireMessage]) -> Vec<Entry> {
    let mut entries = Vec::new();
    for message in messages {
        match message {
            WireMessage::System { content } => {
                if content.starts_with(typic_core::runtime::SUMMARY_PREFIX) {
                    entries.push(Entry::Notice(
                        "Earlier messages were summarised to save room. The summary is kept with the chat."
                            .to_owned(),
                    ));
                }
            }
            WireMessage::User {
                content,
                attachments,
            } => {
                let mut text = content.clone();
                for attachment in attachments {
                    text.push_str(&format!("\n[attached: {}]", attachment.name));
                }
                entries.push(Entry::User {
                    text,
                    queued: false,
                });
            }
            WireMessage::Assistant {
                content,
                reasoning,
                tool_calls,
                stats,
            } => {
                if !content.trim().is_empty() || !reasoning.trim().is_empty() || stats.is_some() {
                    entries.push(Entry::Assistant {
                        text: content.clone(),
                        reasoning: reasoning.clone(),
                        finished: true,
                        stats: *stats,
                    });
                }
                for call in tool_calls {
                    entries.push(Entry::Tool {
                        id: call.id.clone(),
                        name: call.name.clone(),
                        arguments: call.arguments.clone(),
                        state: ToolState::Done,
                        output: String::new(),
                    });
                }
            }
            WireMessage::Tool {
                call_id,
                content,
                is_error,
                ..
            } => {
                for entry in entries.iter_mut().rev() {
                    if let Entry::Tool {
                        id, state, output, ..
                    } = entry
                    {
                        if id == call_id {
                            *state = tool_state(*is_error, content);
                            *output = content.clone();
                            break;
                        }
                    }
                }
            }
        }
    }
    entries
}

fn tool_label(state: &ToolState) -> String {
    match state {
        ToolState::Running => "(running)".to_owned(),
        ToolState::Done => "(ok)".to_owned(),
        ToolState::Blocked(reason) => format!("(blocked: {reason})"),
        ToolState::Failed(message) => format!("(failed: {message})"),
    }
}

/// A code block whose fence is longer than any backtick run in its body.
fn fenced(body: &str) -> String {
    let longest = body.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest.max(2) + 1);
    format!("{fence}\n{body}\n{fence}\n\n")
}

fn write_private(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)?.write_all(text.as_bytes())
}

/// How a finished tool call is shown. A refusal by the policy or the sandbox is kept apart from
/// an ordinary failure, because nothing ran.
pub fn tool_state(is_error: bool, output: &str) -> ToolState {
    match output.strip_prefix("blocked: ") {
        Some(reason) if is_error => {
            ToolState::Blocked(reason.lines().next().unwrap_or("").to_owned())
        }
        _ if is_error => ToolState::Failed(format::first_line(output).to_owned()),
        _ => ToolState::Done,
    }
}

/// One line describing a chat in the list: its prompt-derived title, folder and model.
pub fn session_label(session: &SessionInfo) -> String {
    let title = session
        .title
        .as_deref()
        .filter(|title| !title.trim().is_empty())
        .unwrap_or("Untitled chat");
    format!(
        "{}  ·  {}  ·  {}{}",
        format::clean_terminal(title),
        format::tilde(&format::clean_terminal(&session.workspace)),
        format::describe_model(&session.provider, &session.model),
        if session.busy { "  (working now)" } else { "" }
    )
}

pub fn capability_phrase(capability: &str) -> &'static str {
    match capability {
        "fs_read" => "read a file",
        "fs_write" => "change a file",
        "exec" => "run a command",
        _ => "do something on this computer",
    }
}

/// Turns a failed reply into advice a person can act on, keeping the detail after it.
pub fn explain_failure(message: &str) -> String {
    let advice = if message.contains("HTTP 401") || message.contains("HTTP 403") {
        "The AI service did not accept your key. Use /model to enter it again."
    } else if message.contains("HTTP 404") {
        "The AI service does not know that model. Use /model to choose another."
    } else if message.contains("HTTP 429") {
        "The AI service is busy, or you have reached a limit. Wait a moment and try again."
    } else if message.contains("transport error") {
        "Typic could not reach the AI service. Check your connection, or that your local model is running."
    } else {
        "Something went wrong."
    };
    if message.is_empty() {
        advice.to_owned()
    } else {
        format!("{advice} ({message})")
    }
}

pub fn friendly_error(error: &ErrorBody) -> String {
    match error.code.as_str() {
        codes::BUSY => "Typic is still finishing the last message. Give it a moment.".to_owned(),
        codes::TOO_MANY_TURNS => {
            "Typic is busy with other chats right now. Try again in a moment.".to_owned()
        }
        codes::NOT_FOUND => "That chat no longer exists.".to_owned(),
        _ => error.message.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::crossterm::event::{KeyEventKind, KeyEventState};

    fn info() -> SessionInfo {
        SessionInfo {
            context_window: None,
            input_price: None,
            output_price: None,
            cost_usd: 0.0,
            budget_usd: None,
            id: "s1".into(),
            title: None,
            provider: "demo".into(),
            model: "echo".into(),
            created_ms: 0,
            workspace: "/work".into(),
            mode: "build".into(),
            plan: Vec::new(),
            parent_id: None,
            busy: false,
        }
    }

    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent {
            code,
            modifiers: KeyModifiers::NONE,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        }
    }

    fn ctrl(code: KeyCode) -> KeyEvent {
        KeyEvent {
            modifiers: KeyModifiers::CONTROL,
            ..press(code)
        }
    }

    fn type_text(chat: &mut ChatState, text: &str) {
        for c in text.chars() {
            chat.on_key(press(KeyCode::Char(c)));
        }
    }

    #[test]
    fn enter_sends_the_message_and_marks_the_chat_busy() {
        let mut chat = ChatState::new(info(), false);
        type_text(&mut chat, "hello");
        let effects = chat.on_key(press(KeyCode::Enter));
        assert!(chat.busy);
        assert!(
            matches!(&effects[..], [Effect::Send(Request::SendMessage { text, .. }, Pending::Send)] if text == "hello")
        );
        assert!(chat.input.is_empty());
    }

    #[test]
    fn text_streams_into_one_reply_and_tool_activity_is_recorded() {
        let mut chat = ChatState::new(info(), true);
        chat.loading = false;
        chat.on_event(SessionEvent::TurnStarted);
        chat.on_event(SessionEvent::TextDelta {
            text: "Let me ".into(),
        });
        chat.on_event(SessionEvent::TextDelta {
            text: "look.".into(),
        });
        chat.on_event(SessionEvent::ToolCallStarted {
            call_id: "c1".into(),
            tool: "read_file".into(),
            arguments: r#"{"path":"a.txt"}"#.into(),
        });
        chat.on_event(SessionEvent::ToolCallFinished {
            call_id: "c1".into(),
            tool: "read_file".into(),
            is_error: false,
            output: "1 alpha".into(),
        });
        chat.on_event(SessionEvent::TextDelta {
            text: "Done.".into(),
        });
        chat.on_event(SessionEvent::TurnFinished {
            outcome: "completed".into(),
            message: None,
        });

        assert!(!chat.busy);
        assert_eq!(chat.entries.len(), 3, "{:?}", chat.entries);
        assert!(
            matches!(&chat.entries[0], Entry::Assistant { text, finished: true, .. } if text == "Let me look.")
        );
        assert!(matches!(
            &chat.entries[1],
            Entry::Tool {
                state: ToolState::Done,
                ..
            }
        ));
        assert!(matches!(&chat.entries[2], Entry::Assistant { text, .. } if text == "Done."));
    }

    #[test]
    fn messages_typed_during_a_reply_wait_their_turn() {
        let mut chat = ChatState::new(info(), false);
        type_text(&mut chat, "first");
        chat.on_key(press(KeyCode::Enter));
        type_text(&mut chat, "second");
        let effects = chat.on_key(press(KeyCode::Enter));
        assert!(
            effects.is_empty(),
            "nothing is sent while a reply is running"
        );
        let effects = chat.on_event(SessionEvent::TurnFinished {
            outcome: "completed".into(),
            message: None,
        });
        assert!(
            matches!(&effects[..], [Effect::Send(Request::SendMessage { text, .. }, _)] if text == "second")
        );
        assert!(chat.busy, "the queued message is now in progress");
    }

    #[test]
    fn a_modified_key_never_answers_a_permission_question() {
        let mut chat = ChatState::new(info(), false);
        chat.on_event(SessionEvent::PermissionRequested {
            request_id: 7,
            call_id: "c".into(),
            tool: "exec".into(),
            capability: "exec".into(),
            summary: "npm test".into(),
            preview: None,
        });
        let effects = chat.on_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL));
        assert!(effects.is_empty());
        assert!(chat.asked.is_some(), "the question is still waiting");
        assert!(matches!(
            chat.entries.last(),
            Some(Entry::Decision { answer: None, .. })
        ));
    }

    #[test]
    fn approvals_are_answered_from_the_keyboard_and_recorded() {
        let mut chat = ChatState::new(info(), false);
        chat.on_event(SessionEvent::PermissionRequested {
            request_id: 7,
            call_id: "c".into(),
            tool: "exec".into(),
            capability: "exec".into(),
            summary: "npm test".into(),
            preview: None,
        });
        assert!(chat.asked.is_some());
        let effects = chat.on_key(press(KeyCode::Char('a')));
        assert!(matches!(
            &effects[..],
            [Effect::Send(
                Request::PermissionReply {
                    request_id: 7,
                    allow: true,
                    remember: true,
                    ..
                },
                _
            )]
        ));
        assert!(chat.asked.is_none());
        assert!(matches!(
            chat.entries.last(),
            Some(Entry::Decision {
                answer: Some(true),
                ..
            })
        ));
    }

    #[test]
    fn slash_typing_shows_described_commands_and_tab_selects_one() {
        let mut chat = ChatState::new(info(), false);
        chat.loading = false;
        type_text(&mut chat, "/re");
        assert!(chat.suggestions.len() >= 2, "{:?}", chat.suggestions);
        assert!(
            chat.suggestions
                .iter()
                .all(|suggestion| suggestion.word.starts_with("re")),
            "{:?}",
            chat.suggestions
        );
        assert!(
            chat.suggestions
                .iter()
                .any(|suggestion| suggestion.word == "resume"
                    && suggestion.detail.contains("chat")),
            "{:?}",
            chat.suggestions
        );
        chat.on_key(press(KeyCode::Down));
        assert_eq!(chat.suggestion_index, 1);
        let selected = chat.suggestions[1].word.clone();
        chat.on_key(press(KeyCode::Tab));
        let input = chat.input.text().to_owned();
        assert_eq!(input, format!("/{selected} "));
        assert!(chat.suggestions.is_empty());
    }

    #[test]
    fn a_chat_label_shows_its_prompt_title_and_model() {
        let mut session = info();
        session.title = Some("Fix the login redirect".into());
        session.provider = "opencode-go".into();
        session.model = "deepseek-v4.1-flash".into();
        let label = session_label(&session);
        assert!(label.contains("Fix the login redirect"), "{label}");
        assert!(label.contains("deepseek-v4.1-flash"), "{label}");
        assert!(label.contains("/work"), "{label}");
    }

    #[test]
    fn resume_opens_the_picker_and_selecting_another_chat_opens_it() {
        let mut chat = ChatState::new(info(), true);
        chat.loading = false;
        let effects = chat.command("resume");
        assert!(matches!(
            &effects[..],
            [Effect::Send(Request::ListSessions, Pending::Sessions)]
        ));
        let list = typic_protocol::wire::SessionListResult {
            sessions: vec![
                info(),
                SessionInfo {
                    id: "other".into(),
                    title: Some("another chat".into()),
                    workspace: "/work".into(),
                    ..info()
                },
            ],
        };
        chat.on_response(
            Pending::Sessions,
            Some(serde_json::to_value(list).unwrap()),
            None,
        );
        let Some(Overlay::Sessions(picker)) = &mut chat.overlay else {
            panic!("the picker is open");
        };
        picker.move_by(1);
        let effects = chat.on_key(press(KeyCode::Enter));
        assert!(matches!(&effects[..], [Effect::Open(info)] if info.id == "other"));
    }

    #[test]
    fn escape_stops_a_running_reply_only() {
        let mut idle = ChatState::new(info(), false);
        assert!(idle.on_key(press(KeyCode::Esc)).is_empty());

        let mut busy = ChatState::new(info(), false);
        busy.busy = true;
        assert!(matches!(
            &busy.on_key(press(KeyCode::Esc))[..],
            [Effect::Send(Request::Cancel { .. }, Pending::Cancel)]
        ));
    }

    #[test]
    fn slash_commands_map_to_effects() {
        let mut chat = ChatState::new(info(), false);
        type_text(&mut chat, "/model");
        assert!(matches!(
            &chat.on_key(press(KeyCode::Enter))[..],
            [Effect::OpenSetup]
        ));
        type_text(&mut chat, "/new");
        assert!(matches!(
            &chat.on_key(press(KeyCode::Enter))[..],
            [Effect::Send(Request::CreateSession { workspace: Some(w), .. }, Pending::NewChat)] if w == "/work"
        ));
        assert!(matches!(
            &chat.on_key(ctrl(KeyCode::Char('o')))[..],
            [Effect::Send(Request::ListSessions, Pending::Sessions)]
        ));
    }

    #[test]
    fn history_pairs_tool_results_with_their_calls() {
        let messages = vec![
            WireMessage::User {
                content: "read it".into(),
                attachments: Vec::new(),
            },
            WireMessage::Assistant {
                content: String::new(),
                reasoning: String::new(),
                stats: None,
                tool_calls: vec![typic_protocol::wire::ToolCall {
                    id: "c1".into(),
                    name: "read_file".into(),
                    arguments: "{}".into(),
                }],
            },
            WireMessage::Tool {
                call_id: "c1".into(),
                name: "read_file".into(),
                content: "no such file".into(),
                is_error: true,
            },
        ];
        let entries = history_entries(&messages);
        assert!(
            matches!(&entries[1], Entry::Tool { state: ToolState::Failed(m), .. } if m == "no such file")
        );
    }

    #[test]
    fn failures_explain_what_to_do() {
        assert!(explain_failure("provider returned HTTP 401: bad").contains("/model"));
        assert!(explain_failure("transport error: refused").contains("connection"));
    }
}

#[cfg(test)]
mod turn_tests {
    use super::*;
    use typic_protocol::wire::SessionEvent;

    fn chat() -> ChatState {
        let mut chat = ChatState::new(
            SessionInfo {
                id: "s1".into(),
                title: None,
                provider: "echo".into(),
                model: "echo".into(),
                created_ms: 0,
                workspace: "/work".into(),
                context_window: Some(1000),
                input_price: None,
                output_price: None,
                cost_usd: 0.0,
                budget_usd: None,
                mode: "build".into(),
                plan: Vec::new(),
                parent_id: None,
                busy: false,
            },
            // Resumed, so the welcome notice is not among the entries under test.
            true,
        );
        chat.loading = false;
        chat
    }

    #[test]
    fn reasoning_and_timing_belong_to_the_same_reply() {
        let mut chat = chat();
        chat.on_event(SessionEvent::TurnStarted);
        chat.on_event(SessionEvent::ReasoningDelta {
            text: "weighing it".into(),
        });
        chat.on_event(SessionEvent::TextDelta {
            text: "Done.".into(),
        });
        chat.on_event(SessionEvent::ModelCall {
            ttft_ms: Some(120),
            total_ms: 900,
            input_tokens: 400,
            output_tokens: 30,
            estimated: true,
        });
        let Entry::Assistant {
            text,
            reasoning,
            stats,
            ..
        } = &chat.entries[0]
        else {
            panic!("expected a reply, got {:?}", chat.entries[0]);
        };
        assert_eq!(text, "Done.");
        assert_eq!(reasoning, "weighing it");
        assert_eq!(stats.as_ref().map(|s| s.output_tokens), Some(30));
        assert_eq!(chat.last_input, Some(400));
    }

    #[test]
    fn a_tool_only_response_still_gets_its_footer() {
        let mut chat = chat();
        chat.on_event(SessionEvent::TurnStarted);
        chat.on_event(SessionEvent::ModelCall {
            ttft_ms: None,
            total_ms: 50,
            input_tokens: 10,
            output_tokens: 5,
            estimated: false,
        });
        chat.on_event(SessionEvent::ToolCallStarted {
            call_id: "c".into(),
            tool: "read_file".into(),
            arguments: "{}".into(),
        });
        assert!(
            matches!(&chat.entries[0], Entry::Assistant { text, stats: Some(_), .. } if text.is_empty())
        );
        assert!(matches!(&chat.entries[1], Entry::Tool { .. }));
    }

    #[test]
    fn refusals_are_kept_apart_from_failures_and_keep_their_output() {
        let mut chat = chat();
        chat.on_event(SessionEvent::ToolCallStarted {
            call_id: "a".into(),
            tool: "exec".into(),
            arguments: r#"{"command":"sudo id"}"#.into(),
        });
        chat.on_event(SessionEvent::ToolCallFinished {
            call_id: "a".into(),
            tool: "exec".into(),
            is_error: true,
            output: "blocked: sudo is never allowed".into(),
        });
        chat.on_event(SessionEvent::ToolCallStarted {
            call_id: "b".into(),
            tool: "read_file".into(),
            arguments: "{}".into(),
        });
        chat.on_event(SessionEvent::ToolCallFinished {
            call_id: "b".into(),
            tool: "read_file".into(),
            is_error: true,
            output: "no such file\nat the path".into(),
        });
        assert!(matches!(
            &chat.entries[0],
            Entry::Tool { state: ToolState::Blocked(r), output, .. }
                if r == "sudo is never allowed" && output.starts_with("blocked: ")
        ));
        assert!(matches!(
            &chat.entries[1],
            Entry::Tool { state: ToolState::Failed(m), .. } if m == "no such file"
        ));
    }

    #[test]
    fn a_click_on_a_block_header_opens_and_folds_it() {
        let mut chat = chat();
        chat.view_area.set(Rect::new(0, 2, 80, 20));
        chat.view_top.set(10);
        *chat.toggles.borrow_mut() = vec![Toggle {
            line: 13,
            entry: 4,
            block: Block::Output,
        }];
        // Row 5 on screen is line 10 + (5 - 2) = 13, the header.
        chat.click(3, 5);
        assert!(chat.expanded.contains(&(4, Block::Output)));
        chat.click(3, 5);
        assert!(!chat.expanded.contains(&(4, Block::Output)));
        // Clicks outside the transcript and on other lines do nothing.
        chat.click(3, 0);
        chat.click(3, 6);
        assert!(chat.expanded.is_empty());
    }

    #[test]
    fn expand_all_opens_then_folds_every_block_on_screen() {
        let mut chat = chat();
        *chat.toggles.borrow_mut() = vec![
            Toggle {
                line: 1,
                entry: 0,
                block: Block::Reasoning,
            },
            Toggle {
                line: 5,
                entry: 2,
                block: Block::Stats,
            },
        ];
        chat.expand_all();
        assert_eq!(chat.expanded.len(), 2);
        chat.expand_all();
        assert!(chat.expanded.is_empty());
    }

    #[test]
    fn history_restores_reasoning_stats_and_refusals() {
        use typic_protocol::wire::{Message as WireMessage, ModelStats, ToolCall};
        let messages = vec![
            WireMessage::Assistant {
                content: "Here.".into(),
                reasoning: "thinking".into(),
                tool_calls: vec![ToolCall {
                    id: "c".into(),
                    name: "exec".into(),
                    arguments: "{}".into(),
                }],
                stats: Some(ModelStats {
                    ttft_ms: Some(5),
                    total_ms: 40,
                    input_tokens: 3,
                    output_tokens: 2,
                    estimated: false,
                }),
            },
            WireMessage::Tool {
                call_id: "c".into(),
                name: "exec".into(),
                content: "blocked: nope".into(),
                is_error: true,
            },
        ];
        let entries = history_entries(&messages);
        assert!(matches!(
            &entries[0],
            Entry::Assistant { reasoning, stats: Some(_), .. } if reasoning == "thinking"
        ));
        assert!(matches!(
            &entries[1],
            Entry::Tool { state: ToolState::Blocked(r), .. } if r == "nope"
        ));
    }

    #[test]
    fn the_export_keeps_the_conversation_and_fences_tool_output() {
        let mut chat = chat();
        chat.entries.push(Entry::User {
            text: "list files".into(),
            queued: false,
        });
        chat.entries.push(Entry::Tool {
            id: "c".into(),
            name: "exec".into(),
            arguments: "ls".into(),
            state: ToolState::Done,
            output: "a ``` b".into(),
        });
        let markdown = chat.transcript_markdown();
        assert!(markdown.contains("## You\n\nlist files"), "{markdown}");
        assert!(
            markdown.contains("````\na ``` b\n````"),
            "fence outgrows the body: {markdown}"
        );
    }
}

#[cfg(test)]
mod palette_tests {
    use super::*;
    use typic_protocol::wire::ModelStats;

    fn info_in(folder: &str, id: &str) -> SessionInfo {
        SessionInfo {
            id: id.into(),
            title: None,
            provider: "echo".into(),
            model: "echo".into(),
            created_ms: 0,
            workspace: folder.into(),
            context_window: None,
            input_price: None,
            output_price: None,
            cost_usd: 0.0,
            budget_usd: None,
            mode: "build".into(),
            plan: Vec::new(),
            parent_id: None,
            busy: false,
        }
    }

    fn chat() -> ChatState {
        let mut chat = ChatState::new(info_in("/work", "s1"), true);
        chat.loading = false;
        chat
    }

    fn press(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    #[test]
    fn ctrl_k_opens_the_palette_and_enter_runs_the_chosen_command() {
        let mut chat = chat();
        chat.on_key(press(KeyCode::Char('k'), KeyModifiers::CONTROL));
        assert!(matches!(chat.overlay, Some(Overlay::Palette(_))));
        for c in "stats".chars() {
            chat.on_key(press(KeyCode::Char(c), KeyModifiers::NONE));
        }
        chat.on_key(press(KeyCode::Enter, KeyModifiers::NONE));
        assert!(
            matches!(chat.overlay, Some(Overlay::Stats)),
            "a command may open its own dialog"
        );
    }

    #[test]
    fn escape_closes_the_palette_without_running_anything() {
        let mut chat = chat();
        chat.on_key(press(KeyCode::Char('k'), KeyModifiers::CONTROL));
        let effects = chat.on_key(press(KeyCode::Esc, KeyModifiers::NONE));
        assert!(effects.is_empty());
        assert!(chat.overlay.is_none());
    }

    #[test]
    fn copy_puts_the_last_reply_on_the_clipboard() {
        let mut chat = chat();
        chat.entries.push(Entry::Assistant {
            text: "first answer".into(),
            reasoning: String::new(),
            finished: true,
            stats: None,
        });
        chat.entries.push(Entry::Assistant {
            text: "second answer".into(),
            reasoning: String::new(),
            finished: true,
            stats: None,
        });
        let effects = chat.command("copy");
        assert!(
            matches!(&effects[..], [Effect::Copy(text)] if text == "second answer"),
            "{effects:?}"
        );
    }

    #[test]
    fn copy_without_a_reply_says_so_and_copies_nothing() {
        let mut chat = chat();
        let effects = chat.command("copy");
        assert!(effects.is_empty());
        assert!(
            matches!(chat.entries.last(), Some(Entry::Notice(text)) if text.contains("no reply"))
        );
    }

    #[test]
    fn tab_narrows_the_chats_to_this_folder() {
        let mut chat = chat();
        let all = vec![info_in("/work", "a"), info_in("/elsewhere", "b")];
        chat.session_list = all.clone();
        chat.sessions_here = false;
        chat.overlay = Some(Overlay::Sessions(Picker::new(session_items(&all, None))));
        let Some(Overlay::Sessions(picker)) = &chat.overlay else {
            panic!("the chats list is open");
        };
        assert_eq!(picker.len(), 2);
        chat.on_key(press(KeyCode::Tab, KeyModifiers::NONE));
        assert!(chat.sessions_here);
        let Some(Overlay::Sessions(picker)) = &chat.overlay else {
            panic!("the chats list is still open");
        };
        assert_eq!(picker.len(), 1, "only the chat in this folder remains");
        chat.on_key(press(KeyCode::Tab, KeyModifiers::NONE));
        let Some(Overlay::Sessions(picker)) = &chat.overlay else {
            panic!("the chats list is still open");
        };
        assert_eq!(picker.len(), 2);
    }

    #[test]
    fn stats_add_up_over_the_chat() {
        let entries = vec![
            Entry::Assistant {
                text: "answer".into(),
                reasoning: String::new(),
                finished: true,
                stats: Some(ModelStats {
                    ttft_ms: Some(200),
                    total_ms: 1000,
                    input_tokens: 500,
                    output_tokens: 100,
                    estimated: false,
                }),
            },
            Entry::Tool {
                id: "a".into(),
                name: "exec".into(),
                arguments: "{}".into(),
                state: ToolState::Blocked("no".into()),
                output: String::new(),
            },
            Entry::Tool {
                id: "b".into(),
                name: "read_file".into(),
                arguments: "{}".into(),
                state: ToolState::Failed("missing".into()),
                output: String::new(),
            },
            Entry::Tool {
                id: "c".into(),
                name: "read_file".into(),
                arguments: "{}".into(),
                state: ToolState::Done,
                output: String::new(),
            },
        ];
        let stats = chat_stats(&entries);
        assert_eq!(stats.replies, 1);
        assert_eq!(stats.model_ms, 1000);
        assert_eq!(stats.output_tokens, 100);
        assert_eq!(
            stats.avg_speed,
            Some(125.0),
            "100 tokens over the 800ms of generation"
        );
        assert_eq!(stats.tool_calls, 3);
        assert_eq!(stats.refused, 1);
        assert_eq!(stats.failed, 1);
    }
}
