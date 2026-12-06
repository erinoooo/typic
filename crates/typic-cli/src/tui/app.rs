//! The application: which screen is showing, the link to the service, and the work that
//! follows from what the user and the service do.
//!
//! Anything slow (connecting, starting the service, fetching models) runs on a thread and
//! reports back through the message channel, so the screen keeps responding.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::thread;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
use typic_protocol::client::{Client, FrameWriter};
use typic_protocol::wire::{Request, ServerFrame, SessionEvent, SessionInfo, SessionResult};

use super::chat::ChatState;
use super::setup::{Known, Setup};
use super::theme::Theme;
use super::transcript::Entry;
use crate::settings::{self, Plan};
use crate::{commands, daemon, models};

/// What a response means to the screen that asked for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pending {
    Send,
    Cancel,
    History,
    NewChat,
    Sessions,
    Delete,
    Undo,
    Search,
    OpenFound,
    Forgot,
    Network,
    Quiet,
    Rename,
    Mode,
    ModelSwitch,
    Rewind,
    Diff,
    Compact,
    Fork,
    Rules,
    Audit,
    Redo,
}

/// How the interface should begin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Start {
    New,
    Continue,
    Resume(String),
    Setup,
}

/// Something the app must do on behalf of a screen.
#[derive(Debug)]
pub enum Effect {
    Send(Request, Pending),
    Quit,
    OpenSetup,
    LeaveSetup,
    SavePlan(Plan),
    /// Ask a provider for its models, checking the key on the way.
    FetchModels {
        provider: crate::catalog::Provider,
        key: Option<String>,
    },
    /// Download the catalogue of online services from models.dev.
    FetchCatalog,
    /// A new chat was created: show it.
    Adopt(SessionInfo),
    /// Another chat was chosen: show it and load its history.
    Open(SessionInfo),
    /// Put this text on the clipboard, through the terminal.
    Copy(String),
    /// Remember the network mode in the settings file, so the next start uses it.
    SaveNetwork(String),
}

/// Everything the event loop can receive.
pub enum Msg {
    Key(KeyEvent),
    Mouse(MouseEvent),
    Paste(String),
    Resize,
    Frame {
        generation: u64,
        frame: ServerFrame,
    },
    Lost {
        generation: u64,
        reason: String,
    },
    Connected(Result<Box<Connected>, String>),
    Models {
        provider: String,
        result: Result<Vec<crate::catalog::Model>, String>,
    },
    Catalog(Result<Vec<crate::catalog::Provider>, String>),
    Focus(bool),
    Tick,
}

pub struct Connected {
    client: Client,
    info: SessionInfo,
    resumed: bool,
    /// The service's account of its sandbox, shown in the chat header.
    sandbox: Option<String>,
}

pub enum Screen {
    Starting,
    Setup(Box<Setup>),
    Chat(Box<ChatState>),
    Failed {
        title: String,
        detail: String,
        retry: Option<Start>,
    },
}

pub struct App {
    pub socket: PathBuf,
    pub folder: String,
    pub theme: Theme,
    pub screen: Screen,
    pub quit: bool,
    /// Printed after the terminal is restored.
    pub goodbye: Option<String>,
    dirty: bool,
    /// The chat that was open when `/model` opened the setup page.
    suspended: Option<Box<ChatState>>,
    writer: Option<FrameWriter>,
    /// Frames from older connections carry an older generation and are ignored.
    generation: u64,
    pending: HashMap<u64, Pending>,
    last_start: Option<Start>,
    /// The command-line start requested before setup was shown on a first run.
    requested_start: Option<Start>,
    /// A model chosen from `/model`, applied after the service restarts and the chat resumes.
    pending_model: Option<(String, String)>,
    /// Whether the terminal window currently has focus.
    focused: bool,
    tx: Sender<Msg>,
}

impl App {
    pub fn new(
        socket: PathBuf,
        folder: String,
        theme: Theme,
        tx: Sender<Msg>,
        start: Start,
    ) -> Self {
        let mut app = Self {
            socket,
            folder,
            theme,
            screen: Screen::Starting,
            quit: false,
            goodbye: None,
            dirty: true,
            suspended: None,
            writer: None,
            generation: 0,
            pending: HashMap::new(),
            last_start: None,
            requested_start: Some(start.clone()),
            pending_model: None,
            focused: true,
            tx,
        };
        if start == Start::Setup || !settings::exists() {
            app.open_setup(None);
        } else if let Some(problem) = settings::problem() {
            app.open_setup(Some(format!(
                "Your settings have a problem: {problem}. Choose a provider to fix them."
            )));
        } else {
            app.begin(start, false);
        }
        app
    }

    /// Takes a request to edit the current prompt in `$EDITOR`.
    pub fn take_edit_request(&mut self) -> Option<String> {
        match &mut self.screen {
            Screen::Chat(chat) => chat.edit_request.take(),
            _ => None,
        }
    }

    /// Replaces the chat's prompt with text from an editor.
    pub fn set_input(&mut self, text: String) {
        if let Screen::Chat(chat) = &mut self.screen {
            chat.input.set(text.trim_end_matches('\n'));
        }
    }

    /// Marks the screen for a redraw after an external action.
    pub fn refresh(&mut self) {
        self.dirty = true;
    }

    pub fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }

    /// Whether something on screen moves on its own, so it should be redrawn on a timer.
    pub fn animating(&self) -> bool {
        match &self.screen {
            Screen::Starting => true,
            Screen::Setup(setup) => setup.animating(),
            Screen::Chat(chat) => chat.animating(),
            Screen::Failed { .. } => false,
        }
    }

    pub fn handle(&mut self, msg: Msg) {
        match msg {
            Msg::Key(key) => self.on_key(key),
            Msg::Mouse(mouse) => {
                if matches!(mouse.kind, MouseEventKind::Moved) {
                    return;
                }
                self.on_mouse(mouse)
            }
            Msg::Paste(text) => self.on_paste(&text),
            Msg::Resize => {}
            Msg::Focus(focused) => self.focused = focused,
            Msg::Tick => self.tick(),
            Msg::Frame { generation, frame } => {
                if generation == self.generation {
                    self.on_frame(frame);
                }
            }
            Msg::Lost { generation, reason } => {
                if generation == self.generation {
                    self.on_lost(reason);
                }
            }
            Msg::Connected(result) => self.on_connected(result),
            Msg::Models { provider, result } => {
                let effects = match &mut self.screen {
                    Screen::Setup(setup) => setup.on_models_for(&provider, result),
                    _ => Vec::new(),
                };
                self.run(effects);
            }
            Msg::Catalog(result) => {
                if let Screen::Setup(setup) = &mut self.screen {
                    setup.on_catalog(result);
                }
            }
        }
        self.dirty = true;
    }

    fn tick(&mut self) {
        match &mut self.screen {
            Screen::Chat(chat) => chat.tick(),
            Screen::Setup(setup) => setup.tick(),
            _ => {}
        }
        if self.animating() {
            self.dirty = true;
        }
    }

    fn on_key(&mut self, key: KeyEvent) {
        let ctrl_c =
            key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl_c {
            // While a reply is running, Ctrl+C stops it. Anywhere else it leaves Typic.
            if let Screen::Chat(chat) = &mut self.screen {
                if chat.busy {
                    let effects = chat.on_key(key);
                    self.run(effects);
                    return;
                }
            }
            self.quit = true;
            return;
        }

        if let Screen::Failed { retry, .. } = &self.screen {
            let retry = retry.clone();
            match key.code {
                KeyCode::Char('r') => {
                    if let Some(start) = retry {
                        self.begin(start, false);
                    }
                }
                KeyCode::Char('q') | KeyCode::Esc => self.quit = true,
                _ => {}
            }
            return;
        }

        let effects = match &mut self.screen {
            Screen::Setup(setup) => setup.on_key(key),
            Screen::Chat(chat) => chat.on_key(key),
            _ => Vec::new(),
        };
        self.run(effects);
    }

    /// Mouse input goes to the chat, unless a dialog or a permission question has the focus.
    fn on_mouse(&mut self, mouse: MouseEvent) {
        if let Screen::Chat(chat) = &mut self.screen {
            if chat.overlay.is_none() && chat.asked.is_none() {
                chat.on_mouse(mouse);
            }
        }
    }

    fn on_paste(&mut self, text: &str) {
        match &mut self.screen {
            Screen::Setup(setup) => setup.on_paste(text),
            Screen::Chat(chat) => chat.on_paste(text),
            _ => {}
        }
    }

    fn on_frame(&mut self, frame: ServerFrame) {
        if let ServerFrame::Event { event, .. } = &frame {
            if !self.focused {
                match event {
                    SessionEvent::TurnFinished { .. } => notify("Typic finished"),
                    SessionEvent::PermissionRequested { .. } => notify("Typic needs you"),
                    _ => {}
                }
            }
            match event {
                SessionEvent::TurnStarted => set_title("Typic — running"),
                SessionEvent::TurnFinished { .. } => set_title("Typic — done"),
                SessionEvent::PermissionRequested { .. } => set_title("Typic — needs you"),
                _ => {}
            }
        }
        match frame {
            ServerFrame::Event {
                session_id, event, ..
            } => {
                let effects = match &mut self.screen {
                    Screen::Chat(chat) if chat.info.id == session_id => chat.on_event(event),
                    _ => Vec::new(),
                };
                self.run(effects);
            }
            ServerFrame::Response { id, result, error } => {
                let kind = self.pending.remove(&id).unwrap_or(Pending::Quiet);
                let effects = match &mut self.screen {
                    Screen::Chat(chat) => chat.on_response(kind, result, error),
                    _ => Vec::new(),
                };
                self.run(effects);
            }
        }
    }

    fn on_lost(&mut self, reason: String) {
        self.writer = None;
        let retry = match &self.screen {
            Screen::Chat(chat) => Some(Start::Resume(chat.info.id.clone())),
            _ => self.last_start.clone(),
        };
        self.screen = Screen::Failed {
            title: "Lost the connection to Typic".to_owned(),
            detail: format!("{reason}.\nYour chat is saved. Press r to reconnect, or q to quit."),
            retry,
        };
    }

    fn on_connected(&mut self, result: Result<Box<Connected>, String>) {
        match result {
            Ok(connected) => {
                let Connected {
                    client,
                    info,
                    resumed,
                    sandbox,
                } = *connected;
                let (reader, writer) = client.split();
                self.writer = Some(writer);
                self.spawn_reader(reader);
                self.suspended = None;
                let mut chat = ChatState::new(info.clone(), resumed);
                chat.keys = super::keys::KeyBindings::load();
                chat.sandbox = sandbox;
                self.screen = Screen::Chat(Box::new(chat));
                if let Some((provider, model)) = self.pending_model.take() {
                    self.send_or_report(
                        Request::SetSessionModel {
                            session_id: info.id.clone(),
                            provider,
                            model,
                        },
                        Pending::ModelSwitch,
                    );
                }
                if resumed {
                    self.send_or_report(
                        Request::GetHistory {
                            session_id: info.id,
                            offset: 0,
                            limit: None,
                        },
                        Pending::History,
                    );
                }
            }
            Err(message) => {
                self.screen = Screen::Failed {
                    title: "Typic could not start".to_owned(),
                    detail: format!("{message}\n\nPress r to try again, or q to quit."),
                    retry: self.last_start.clone(),
                };
            }
        }
    }

    fn spawn_reader(&self, mut reader: typic_protocol::client::FrameReader) {
        let generation = self.generation;
        let tx = self.tx.clone();
        thread::spawn(move || {
            loop {
                match reader.next_frame() {
                    Ok(Some(frame)) => {
                        if tx.send(Msg::Frame { generation, frame }).is_err() {
                            return;
                        }
                    }
                    Ok(None) => {
                        let _ = tx.send(Msg::Lost {
                            generation,
                            reason: "the service closed the connection".to_owned(),
                        });
                        return;
                    }
                    Err(error) => {
                        let _ = tx.send(Msg::Lost {
                            generation,
                            reason: error.to_string(),
                        });
                        return;
                    }
                }
            }
        });
    }

    /// Connects on a background thread. `stop_first` restarts a running service so that new
    /// settings take effect.
    fn begin(&mut self, start: Start, stop_first: bool) {
        self.generation += 1;
        self.writer = None;
        self.pending.clear();
        self.last_start = Some(start.clone());
        self.screen = Screen::Starting;
        let socket = self.socket.clone();
        let folder = self.folder.clone();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let result = connect(&socket, &folder, &start, stop_first).map(Box::new);
            let _ = tx.send(Msg::Connected(result));
        });
    }

    fn open_setup(&mut self, notice: Option<String>) {
        self.show_setup(Setup::new(Known::load(), false, notice));
    }

    fn run(&mut self, effects: Vec<Effect>) {
        for effect in effects {
            match effect {
                Effect::Send(request, kind) => self.send_or_report(request, kind),
                Effect::Quit => self.quit = true,
                Effect::Copy(text) => copy_to_clipboard(&text),
                Effect::SaveNetwork(mode) => {
                    if let Err(error) = settings::set_network_at(&settings::path(), &mode) {
                        if let Screen::Chat(chat) = &mut self.screen {
                            chat.entries.push(Entry::Error(format!(
                                "The network mode could not be saved: {error}"
                            )));
                        }
                    }
                }
                Effect::OpenSetup => self.open_setup_from_chat(),
                Effect::LeaveSetup => self.leave_setup(),
                Effect::SavePlan(plan) => self.save(plan),
                Effect::FetchModels { provider, key } => self.fetch_models(provider, key),
                Effect::FetchCatalog => self.fetch_catalog(),
                Effect::Adopt(info) => self.show_chat(info, false),
                Effect::Open(info) => self.show_chat(info, true),
            }
        }
    }

    /// Called once the user has left: says where the chat can be found again. A chat that was
    /// created by merely opening Typic and never used is removed instead of polluting /resume.
    pub fn prepare_goodbye(&mut self) {
        let empty = match &self.screen {
            Screen::Chat(chat) if chat.is_fresh_and_empty() => Some(chat.info.id.clone()),
            _ => None,
        };
        if let Some(id) = empty {
            let _ = self.send(Request::DeleteSession { session_id: id }, Pending::Quiet);
            return;
        }
        if let Screen::Chat(chat) = &self.screen {
            self.goodbye = Some(format!(
                "Your chat is saved. Come back to it with:  typic resume {}",
                chat.info.id
            ));
        }
    }

    fn send(&mut self, request: Request, kind: Pending) -> Result<(), String> {
        let writer = self
            .writer
            .as_mut()
            .ok_or_else(|| "Typic is not connected to its service.".to_owned())?;
        let id = writer
            .send(request)
            .map_err(|e| format!("Lost the connection to Typic's service ({e})."))?;
        self.pending.insert(id, kind);
        Ok(())
    }

    fn send_or_report(&mut self, request: Request, kind: Pending) {
        let was_send = matches!(kind, Pending::Send);
        let was_history = matches!(kind, Pending::History);
        if let Err(message) = self.send(request, kind) {
            if let Screen::Chat(chat) = &mut self.screen {
                if was_send {
                    // The service never accepted this message. Do not leave the interface
                    // believing a turn is running.
                    chat.busy = false;
                    chat.status = None;
                }
                if was_history {
                    chat.loading = false;
                }
                chat.entries.push(Entry::Error(message));
            }
        }
    }

    fn show_chat(&mut self, info: SessionInfo, resumed: bool) {
        let old = match &self.screen {
            Screen::Chat(old) => Some((old.info.id.clone(), old.is_fresh_and_empty())),
            _ => None,
        };
        if let Some((id, empty)) = old {
            self.send_or_report(
                Request::Unsubscribe {
                    session_id: id.clone(),
                },
                Pending::Quiet,
            );
            if empty {
                self.send_or_report(Request::DeleteSession { session_id: id }, Pending::Quiet);
            }
        }
        // A response for the chat being left must not be applied to the new one.
        self.pending.clear();
        let mut chat = ChatState::new(info.clone(), resumed);
        chat.keys = super::keys::KeyBindings::load();
        self.screen = Screen::Chat(Box::new(chat));
        self.send_or_report(
            Request::Subscribe {
                session_id: info.id.clone(),
            },
            Pending::Quiet,
        );
        if resumed {
            self.send_or_report(
                Request::GetHistory {
                    session_id: info.id,
                    offset: 0,
                    limit: None,
                },
                Pending::History,
            );
        }
    }

    fn open_setup_from_chat(&mut self) {
        let previous = std::mem::replace(&mut self.screen, Screen::Starting);
        match previous {
            Screen::Chat(chat) => {
                self.suspended = Some(chat);
                self.show_setup(Setup::new(Known::load(), true, None));
            }
            other => self.screen = other,
        }
    }

    fn leave_setup(&mut self) {
        match self.suspended.take() {
            Some(chat) => self.screen = Screen::Chat(chat),
            None => self.quit = true,
        }
    }

    fn save(&mut self, plan: Plan) {
        match settings::apply(&plan) {
            Ok(()) => {
                // `/model` suspends the chat while setup is open. Save the choice, restart
                // the service so it sees any new provider/key, then resume the same chat and
                // switch its model in place.
                if let Some(chat) = self.suspended.take() {
                    let id = chat.info.id.clone();
                    self.pending_model = Some((plan.id.clone(), plan.model.clone()));
                    if chat.is_fresh_and_empty() {
                        let _ =
                            self.send(Request::DeleteSession { session_id: id }, Pending::Quiet);
                        self.begin(Start::New, true);
                    } else {
                        self.begin(Start::Resume(id), true);
                    }
                    return;
                }
                // Keep the command the user ran on a first-run setup: `typic -c` or
                // `typic resume <id>` should not turn into a brand-new chat after choosing a
                // provider.
                let start = self.requested_start.clone().unwrap_or(Start::New);
                let start = if start == Start::Setup {
                    Start::New
                } else {
                    start
                };
                // The running service still has the old settings, so it is restarted.
                self.begin(start, true);
            }
            Err(message) => {
                if let Screen::Setup(setup) = &mut self.screen {
                    setup.save_failed(message);
                }
            }
        }
    }

    fn fetch_models(&self, provider: crate::catalog::Provider, key: Option<String>) {
        let tx = self.tx.clone();
        let id = provider.id.clone();
        thread::spawn(move || {
            let result = models::for_provider(&provider, key.as_deref());
            let _ = tx.send(Msg::Models {
                provider: id,
                result,
            });
        });
    }

    fn fetch_catalog(&self) {
        let tx = self.tx.clone();
        thread::spawn(move || {
            let _ = tx.send(Msg::Catalog(crate::catalog::download()));
        });
    }

    /// Shows a setup page and starts whatever it needs, such as the catalogue download.
    fn show_setup(&mut self, setup: Setup) {
        let effects = setup.start();
        self.screen = Screen::Setup(Box::new(setup));
        self.run(effects);
    }
}

/// A focus-aware terminal notification and title update. The bell is the fallback that works
/// everywhere; OSC 9 is understood by many modern terminals and ignored by the rest.
fn notify(message: &str) {
    use std::io::Write;
    let mut out = std::io::stdout().lock();
    let _ = write!(out, "\x07\x1b]9;{message}\x07");
    let _ = out.flush();
}

fn set_title(title: &str) {
    let _ = ratatui::crossterm::execute!(
        std::io::stdout(),
        ratatui::crossterm::terminal::SetTitle(title)
    );
}

/// Connects to the service, creates or finds the chat, and subscribes to it. Runs on a thread.
fn connect(
    socket: &std::path::Path,
    folder: &str,
    start: &Start,
    stop_first: bool,
) -> Result<Connected, String> {
    if stop_first {
        daemon::stop_if_running(socket)?;
    }
    let mut client = daemon::connect_or_start(socket)?;
    let (info, resumed) = match start {
        Start::New | Start::Setup => (create(&mut client, folder)?, false),
        Start::Continue => match commands::in_folder(&mut client, folder)?.into_iter().next() {
            Some(info) => (info, true),
            None => (create(&mut client, folder)?, false),
        },
        Start::Resume(prefix) => (commands::find_one(&mut client, prefix)?, true),
    };
    commands::call::<serde_json::Value>(
        &mut client,
        Request::Subscribe {
            session_id: info.id.clone(),
        },
    )?;
    // Older services do not report a sandbox; the header then says nothing about it.
    let sandbox =
        commands::call::<typic_protocol::wire::StatusResult>(&mut client, Request::Status)
            .ok()
            .map(|status| status.sandbox);
    Ok(Connected {
        client,
        info,
        resumed,
        sandbox,
    })
}

fn create(client: &mut Client, folder: &str) -> Result<SessionInfo, String> {
    let reply: SessionResult = commands::call(
        client,
        Request::CreateSession {
            title: None,
            provider: None,
            model: None,
            workspace: Some(folder.to_owned()),
        },
    )?;
    Ok(reply.session)
}

/// Sends the text to the clipboard with an OSC 52 sequence. Terminals that do not support it
/// ignore it, so nothing is lost but the copy.
fn copy_to_clipboard(text: &str) {
    use std::io::Write;
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(super::clipboard::osc52(text).as_bytes());
    let _ = out.flush();
}
