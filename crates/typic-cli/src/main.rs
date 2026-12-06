//! `typic`: chat with an AI assistant that can read and change files in the folder you are in.
//!
//! There is nothing to start by hand. The first `typic` asks which AI model to use, starts
//! the background service it needs, and then opens a chat in the current folder.

mod acp;
mod catalog;
mod commands;
mod custom;
mod daemon;
mod exec;
mod format;
mod models;
mod settings;
mod tui;
mod web;

use std::env;
use std::path::PathBuf;
use std::process::ExitCode;

use tui::Start;
use typic_protocol::paths::default_socket_path;

/// Identifies this client to the service.
pub const CLIENT_NAME: &str = concat!("typic/", env!("CARGO_PKG_VERSION"));

const HELP: &str = "\
Typic chats with an AI assistant that can read and change files in the folder you are in.

USAGE:
    typic               Start a new chat in this folder
    typic -c            Continue the latest chat in this folder
    typic resume <id>   Open an earlier chat (the first few characters of its id are enough)
    typic attach <id>   Open a chat in another window (an alias for resume)
    typic sessions      List your chats
    typic audit <id>    Show tool and approval records for a chat
    typic delete <id>   Delete a chat
    typic setup         Choose or change the AI model
    typic network       Show or set what commands may reach: off, trusted or full
    typic exec \"...\"    Run one prompt without the full-screen interface (also `-p`)
    typic doctor        Check the settings, sandbox and service
    typic protocol schema  Print the protocol's JSON Schema
    typic serve --listen ADDR --token-file PATH   Accept authenticated TCP clients
    typic acp           Speak the Agent Client Protocol on stdin/stdout
    typic web           Open your chats in a browser (--port N to pick the port)
    typic skills        List the skills available in this folder
    typic stop          Stop the background service
    typic help          Show this help

Typic asks before it changes files or runs commands. Inside a chat, type /help.
";

fn main() -> ExitCode {
    // A typic program started inside a command's sandbox is the relay for trusted network
    // access, and does nothing else. This comes before anything else starts.
    let arguments: Vec<std::ffi::OsString> = env::args_os().collect();
    if let Some(code) = typic_core::tools::netproxy::init_from_args(&arguments) {
        std::process::exit(code);
    }
    // Writing to a closed pipe (for example `typic resume ID | head`) should end quietly, as it
    // does for other command-line tools, rather than panic.
    #[cfg(unix)]
    // SAFETY: restoring the default SIGPIPE disposition is a plain signal-table update made
    // before any other thread starts.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{}", format::clean_terminal(&message));
            ExitCode::FAILURE
        }
    }
}

/// The port given with `--port`, or 0 for any free port. An invalid value is an error, not an
/// invitation to start on a random port.
fn port_flag(args: &[String]) -> Result<u16, String> {
    let Some(index) = args.iter().position(|a| a == "--port") else {
        return Ok(0);
    };
    let value = args
        .get(index + 1)
        .ok_or_else(|| "`--port` needs a port number".to_owned())?;
    value
        .parse()
        .map_err(|_| format!("`--port` needs a number between 1 and 65535, not \"{value}\""))
}

fn run() -> Result<(), String> {
    let mut args: Vec<String> = env::args_os()
        .skip(1)
        .map(|argument| {
            argument
                .into_string()
                .map_err(|_| "Typic's arguments must be valid UTF-8".to_owned())
        })
        .collect::<Result<_, _>>()?;
    let socket = take_socket_flag(&mut args)?.unwrap_or_else(default_socket_path);

    let command = args.first().cloned().unwrap_or_default();
    let argument = args.get(1).cloned();
    match command.as_str() {
        "" => tui::run(socket, Start::New),
        "-c" | "--continue" => tui::run(socket, Start::Continue),
        "resume" | "attach" => match argument {
            Some(id) => tui::run(socket, Start::Resume(id)),
            None => Err(
                "Which chat? See them with `typic sessions`, then run `typic resume <id>`.".into(),
            ),
        },
        "sessions" => commands::sessions(&socket, args.iter().any(|arg| arg == "--json")),
        "audit" => commands::audit(&socket, argument.as_ref()),
        "delete" => commands::delete(&socket, argument.as_ref()),
        "setup" => tui::run(socket, Start::Setup),
        "network" => commands::network(&socket, argument.as_deref()),
        "web" => web::serve(&socket, port_flag(&args)?),
        "skills" => commands::skills(),
        "exec" | "-p" | "--print" => exec::run(&socket, &args[1..]),
        "doctor" => commands::doctor(&socket),
        "protocol" => {
            if argument.as_deref() == Some("schema") {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&typic_protocol::schema())
                        .map_err(|e| e.to_string())?
                );
                Ok(())
            } else {
                Err("Use `typic protocol schema`.".to_owned())
            }
        }
        "stop" => daemon::stop(&socket),
        // For service managers and debugging. Normal use never needs it.
        "serve" => {
            let listen = take_flag(&mut args, "--listen");
            let token_file = take_flag(&mut args, "--token-file").map(PathBuf::from);
            if listen.is_none() && token_file.is_none() {
                daemon::serve(&socket)
            } else {
                daemon::serve_with(&socket, listen, token_file)
            }
        }
        "acp" => acp::run(&socket),
        "help" | "-h" | "--help" => {
            print!("{HELP}");
            Ok(())
        }
        "-V" | "--version" => {
            println!("typic {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        other => Err(format!(
            "I don't know the command \"{other}\".\nTo write a message, run `typic` on its own.\nSee `typic help` for the list of commands."
        )),
    }
}

/// Takes `--name VALUE` from anywhere in the argument list.
fn take_flag(args: &mut Vec<String>, name: &str) -> Option<String> {
    let index = args.iter().position(|arg| arg == name)?;
    if index + 1 >= args.len() {
        return None;
    }
    let value = args.remove(index + 1);
    args.remove(index);
    Some(value)
}

/// Hidden option for advanced setups: `--socket PATH` (or the `TYPIC_SOCKET` variable).
fn take_socket_flag(args: &mut Vec<String>) -> Result<Option<PathBuf>, String> {
    let Some(index) = args.iter().position(|a| a == "--socket" || a == "-s") else {
        return Ok(None);
    };
    if index + 1 >= args.len() {
        return Err("`--socket` needs a path".into());
    }
    let path = PathBuf::from(args.remove(index + 1));
    args.remove(index);
    Ok(Some(path))
}
