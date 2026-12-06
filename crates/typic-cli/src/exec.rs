//! `typic exec`: one non-interactive turn, for scripts and CI.
//!
//! The prompt is sent through the same protocol as the TUI. Events are printed as they arrive;
//! `--json` emits one JSON object per line, ending with a result object. Permissions are denied
//! unless `--yes` is given, so a headless run cannot silently execute commands.

use std::io::Write;
use std::path::Path;
use std::time::Duration;

use serde_json::json;
use typic_protocol::client::Client;
use typic_protocol::wire::{Request, SessionEvent, SessionResult};

use crate::{commands, daemon};

#[derive(Debug, Default)]
struct Options {
    prompt: String,
    json: bool,
    session: Option<String>,
    continue_latest: bool,
    workspace: Option<String>,
    provider: Option<String>,
    model: Option<String>,
    yes: bool,
    attachments: Vec<String>,
}

pub fn run(socket: &Path, args: &[String]) -> Result<(), String> {
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        println!("{HELP}");
        return Ok(());
    }
    let options = parse(args)?;
    let mut client = daemon::connect_or_start(socket)?;
    let workspace = options.workspace.clone().unwrap_or_else(|| {
        std::env::current_dir()
            .unwrap_or_default()
            .display()
            .to_string()
    });
    let info = if let Some(id) = &options.session {
        commands::find_one(&mut client, id)?
    } else if options.continue_latest {
        match commands::in_folder(&mut client, &workspace)?
            .into_iter()
            .next()
        {
            Some(info) => info,
            None => create(&mut client, &options, &workspace)?,
        }
    } else {
        create(&mut client, &options, &workspace)?
    };
    commands::call::<serde_json::Value>(
        &mut client,
        Request::Subscribe {
            session_id: info.id.clone(),
        },
    )?;
    client
        .set_read_timeout(Some(Duration::from_secs(300)))
        .map_err(|e| format!("cannot set a read timeout: {e}"))?;
    commands::call::<serde_json::Value>(
        &mut client,
        Request::SendMessage {
            session_id: info.id.clone(),
            text: options.prompt.clone(),
            attachments: options
                .attachments
                .iter()
                .map(|path| typic_protocol::wire::Attachment { path: path.clone() })
                .collect(),
        },
    )?;

    let mut text = String::new();
    let (outcome, message) = loop {
        let frame = match client.next_frame() {
            Ok(Some(frame)) => frame,
            Ok(None) => return Err("the service closed the connection".to_owned()),
            Err(error) => return Err(error.to_string()),
        };
        let typic_protocol::wire::ServerFrame::Event {
            session_id, event, ..
        } = frame
        else {
            continue;
        };
        if session_id != info.id {
            continue;
        }
        let event_for_json = serde_json::to_value(&event).ok();
        match event {
            SessionEvent::TextDelta { text: delta } => {
                text.push_str(&delta);
                if !options.json {
                    print!("{delta}");
                    let _ = std::io::stdout().flush();
                }
            }
            SessionEvent::ReasoningDelta { .. } => {}
            SessionEvent::ToolCallStarted { tool, .. } => {
                if options.json {
                    println!(
                        "{}",
                        json!({"type": "tool_started", "tool": tool, "session_id": info.id})
                    );
                }
            }
            SessionEvent::PermissionRequested {
                request_id, tool, ..
            } => {
                let allowed = options.yes;
                commands::call::<serde_json::Value>(
                    &mut client,
                    Request::PermissionReply {
                        session_id: info.id.clone(),
                        request_id,
                        allow: allowed,
                        remember: false,
                    },
                )?;
                if !allowed && !options.json {
                    eprintln!("denied {tool}: pass --yes to allow tools in headless runs");
                }
            }
            SessionEvent::TurnFinished {
                outcome: finished,
                message: error,
            } => break (finished, error),
            _ => {}
        }
        if options.json {
            println!(
                "{}",
                json!({"type": "event", "session_id": info.id, "event": event_for_json})
            );
        }
    };
    if options.json {
        println!(
            "{}",
            json!({
                "type": "result",
                "session_id": info.id,
                "outcome": outcome,
                "text": text,
                "message": message,
            })
        );
    } else if !text.ends_with('\n') {
        println!();
    }
    if outcome == "completed" {
        Ok(())
    } else {
        Err(message.unwrap_or_else(|| format!("the turn ended: {outcome}")))
    }
}

fn create(
    client: &mut Client,
    options: &Options,
    workspace: &str,
) -> Result<typic_protocol::wire::SessionInfo, String> {
    let reply: SessionResult = commands::call(
        client,
        Request::CreateSession {
            title: None,
            provider: options.provider.clone(),
            model: options.model.clone(),
            workspace: Some(workspace.to_owned()),
        },
    )?;
    Ok(reply.session)
}

fn parse(args: &[String]) -> Result<Options, String> {
    let mut options = Options::default();
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--json" => options.json = true,
            "--yes" | "-y" => options.yes = true,
            "--continue" | "-c" => options.continue_latest = true,
            "--session" | "--resume" => {
                index += 1;
                options.session = Some(args.get(index).ok_or("`--session` needs an id")?.clone());
            }
            "--workspace" | "--cwd" => {
                index += 1;
                options.workspace = Some(
                    args.get(index)
                        .ok_or("`--workspace` needs a folder")?
                        .clone(),
                );
            }
            "--provider" => {
                index += 1;
                options.provider =
                    Some(args.get(index).ok_or("`--provider` needs a name")?.clone());
            }
            "--attach" => {
                index += 1;
                options.attachments.push(
                    args.get(index)
                        .ok_or("`--attach` needs a file path")?
                        .clone(),
                );
            }
            "--model" | "-m" => {
                index += 1;
                options.model = Some(args.get(index).ok_or("`--model` needs a name")?.clone());
            }
            "--help" | "-h" => {
                return Err(HELP.to_owned());
            }
            other if other.starts_with('-') => {
                return Err(format!("unknown option `{other}`\n\n{HELP}"));
            }
            other => {
                if !options.prompt.is_empty() {
                    options.prompt.push(' ');
                }
                options.prompt.push_str(other);
            }
        }
        index += 1;
    }
    if options.prompt.trim().is_empty() {
        return Err(HELP.to_owned());
    }
    Ok(options)
}

pub const HELP: &str = "\
Run one prompt without the full-screen interface.

USAGE:
    typic exec [OPTIONS] <PROMPT>
    typic -p [OPTIONS] <PROMPT>

OPTIONS:
    --json             Emit JSON Lines events and a final result object
    --session <id>     Use an existing chat
    -c, --continue     Continue the latest chat in this folder
    --workspace <dir>  Folder to work in (default: the current folder)
    --provider <name>  Provider for a new chat
    -m, --model <name> Model for a new chat
    --attach <path>    Attach an image or PDF (repeatable)
    -y, --yes          Allow tools without asking (headless runs deny them by default)
    -h, --help         Show this help

EXIT STATUS:
    0  the turn completed
    1  the turn failed, was cancelled, or a request failed
    2  bad usage

Typic's service is started automatically. Use `--json` for machine-readable output.";
