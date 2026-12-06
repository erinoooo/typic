//! The full-screen interface.
//!
//! [`run`] takes over the terminal, drives the [`App`] from one stream of messages (keys,
//! service frames, model lists), and restores the terminal however it ends.

pub mod app;
pub mod chat;
pub mod clipboard;
pub mod highlight;
pub mod input;
pub mod keys;
pub mod markdown;
pub mod picker;
pub mod render;
pub mod setup;
pub mod theme;
pub mod transcript;
pub mod widgets;

use std::io::{IsTerminal, stdout};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::Duration;

use ratatui::crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableFocusChange,
    EnableMouseCapture, Event, KeyEventKind,
};
use ratatui::crossterm::execute;
use ratatui::crossterm::terminal::{Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen};

pub use app::Start;
use app::{App, Msg};
use theme::Theme;

/// How often animations (spinners) advance while something is happening.
const ANIMATION_INTERVAL: Duration = Duration::from_millis(100);
/// How long to sleep when nothing is animating.
const IDLE_INTERVAL: Duration = Duration::from_secs(1);

/// Runs the interface until the user leaves. Returns a message for the terminal afterwards.
pub fn run(socket: PathBuf, start: Start) -> Result<(), String> {
    let folder = std::env::current_dir()
        .and_then(|d| d.canonicalize())
        .map_err(|e| format!("cannot find the folder you are in: {e}"))?
        .display()
        .to_string();

    if !stdout().is_terminal() {
        return Err(
            "Typic's chat needs a terminal window. Run `typic` directly in a terminal.".to_owned(),
        );
    }
    let mut terminal = ratatui::try_init().map_err(|e| format!("cannot use this terminal: {e}"))?;
    let _ = execute!(
        stdout(),
        EnableBracketedPaste,
        EnableMouseCapture,
        EnableFocusChange
    );
    let (tx, rx) = mpsc::channel::<Msg>();
    spawn_input(tx.clone());
    let mut app = App::new(socket, folder, Theme::detect(), tx, start);

    let outcome = event_loop(&mut terminal, &mut app, &rx);
    app.prepare_goodbye();

    let _ = execute!(
        stdout(),
        DisableMouseCapture,
        DisableBracketedPaste,
        ratatui::crossterm::event::DisableFocusChange
    );
    let _ = ratatui::try_restore();
    let _ = execute!(stdout(), ratatui::crossterm::terminal::SetTitle("Typic"));
    outcome?;
    if let Some(goodbye) = app.goodbye {
        println!("{goodbye}");
    }
    Ok(())
}

fn event_loop(
    terminal: &mut ratatui::DefaultTerminal,
    app: &mut App,
    rx: &Receiver<Msg>,
) -> Result<(), String> {
    loop {
        let wait = if app.animating() {
            ANIMATION_INTERVAL
        } else {
            IDLE_INTERVAL
        };
        match rx.recv_timeout(wait) {
            Ok(msg) => app.handle(msg),
            Err(RecvTimeoutError::Timeout) => app.handle(Msg::Tick),
            Err(RecvTimeoutError::Disconnected) => break,
        }
        if let Some(text) = app.take_edit_request() {
            edit_prompt(terminal, app, text);
        }
        // Handle everything that has already arrived before drawing once.
        while let Ok(msg) = rx.try_recv() {
            app.handle(msg);
            if app.quit {
                break;
            }
        }
        if app.quit {
            break;
        }
        if app.take_dirty() {
            terminal
                .draw(|frame| render::draw(frame, app))
                .map_err(|e| format!("cannot draw the screen: {e}"))?;
        }
    }
    Ok(())
}

/// Opens the current prompt in `$VISUAL`/`$EDITOR`, then returns to the TUI.
fn edit_prompt(terminal: &mut ratatui::DefaultTerminal, app: &mut App, text: String) {
    let path = std::env::temp_dir().join(format!("typic-prompt-{}.md", std::process::id()));
    if std::fs::write(&path, &text).is_err() {
        return;
    }
    let _ = execute!(
        stdout(),
        LeaveAlternateScreen,
        DisableMouseCapture,
        DisableBracketedPaste,
        ratatui::crossterm::event::DisableFocusChange
    );
    let _ = ratatui::crossterm::terminal::disable_raw_mode();
    let editor = std::env::var("VISUAL")
        .or_else(|_| std::env::var("EDITOR"))
        .unwrap_or_else(|_| "vi".to_owned());
    let _ = std::process::Command::new("sh")
        .arg("-c")
        .arg(format!("{editor} \"$1\""))
        .arg("typic-editor")
        .arg(&path)
        .status();
    let edited = std::fs::read_to_string(&path).unwrap_or(text);
    let _ = std::fs::remove_file(&path);
    let _ = ratatui::crossterm::terminal::enable_raw_mode();
    let _ = execute!(
        stdout(),
        EnterAlternateScreen,
        EnableMouseCapture,
        EnableBracketedPaste,
        EnableFocusChange,
        Clear(ClearType::All)
    );
    let _ = terminal.clear();
    app.set_input(edited);
    app.refresh();
}

/// Reads the keyboard and window events on a thread of their own.
fn spawn_input(tx: Sender<Msg>) {
    thread::spawn(move || {
        loop {
            let message = match event::read() {
                Ok(Event::Key(key)) if key.kind == KeyEventKind::Press => Msg::Key(key),
                Ok(Event::Mouse(mouse)) => Msg::Mouse(mouse),
                Ok(Event::Paste(text)) => Msg::Paste(text),
                Ok(Event::Resize(_, _)) => Msg::Resize,
                Ok(Event::FocusGained) => Msg::Focus(true),
                Ok(Event::FocusLost) => Msg::Focus(false),
                Ok(_) => continue,
                Err(_) => return,
            };
            if tx.send(message).is_err() {
                return;
            }
        }
    });
}
