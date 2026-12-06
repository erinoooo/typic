//! The simple chat-management commands: `sessions` and `delete`.

use std::io::{self, BufRead, Write};
use std::path::Path;

use serde::de::DeserializeOwned;
use typic_protocol::client::Client;
use typic_protocol::wire::{Request, SessionInfo, SessionListResult};

use crate::{daemon, format};

/// `typic sessions`: lists chats, newest first.
pub fn sessions(socket: &Path, json: bool) -> Result<(), String> {
    let mut client = daemon::connect_or_start(socket)?;
    let list: SessionListResult = call(&mut client, Request::ListSessions)?;
    if json {
        println!(
            "{}",
            serde_json::to_string(&list.sessions).map_err(|e| e.to_string())?
        );
        return Ok(());
    }
    if list.sessions.is_empty() {
        println!("You have no chats yet. Start one with `typic`.");
        return Ok(());
    }
    println!("Your chats, newest first:\n");
    for session in &list.sessions {
        let title = session
            .title
            .as_deref()
            .filter(|title| !title.trim().is_empty())
            .unwrap_or("Untitled chat");
        println!(
            "  {}  {:<44}  {:<30}  {}  {}",
            session.id,
            format::shorten(&format::clean_terminal(title), 44),
            format::shorten(
                &format::clean_terminal(&format::tilde(&session.workspace)),
                30
            ),
            format::utc_timestamp(session.created_ms),
            format::clean_terminal(&format::describe_model(&session.provider, &session.model)),
        );
    }
    println!("\nOpen one with:  typic resume <id>   (the first few characters are enough)");
    Ok(())
}

/// `typic delete <id>`: removes a chat after asking.
pub fn delete(socket: &Path, prefix: Option<&String>) -> Result<(), String> {
    let prefix = prefix.ok_or("Which chat? Use `typic sessions` to see them.")?;
    let mut client = daemon::connect_or_start(socket)?;
    let session = find_one(&mut client, prefix)?;
    let question = format!(
        "Delete the chat in {} from {}? It cannot be undone. [y/N]",
        format::tilde(&session.workspace),
        format::utc_timestamp(session.created_ms)
    );
    if !confirm(&question) {
        println!("Kept it.");
        return Ok(());
    }
    call::<serde_json::Value>(
        &mut client,
        Request::DeleteSession {
            session_id: session.id.clone(),
        },
    )?;
    println!("Deleted.");
    Ok(())
}

/// Finds the one chat whose id starts with `prefix`.
pub fn find_one(client: &mut Client, prefix: &str) -> Result<SessionInfo, String> {
    let list: SessionListResult = call(client, Request::ListSessions)?;
    let mut matches: Vec<SessionInfo> = list
        .sessions
        .into_iter()
        .filter(|s| s.id.starts_with(prefix))
        .collect();
    match matches.len() {
        0 => Err(format!(
            "No chat starts with \"{prefix}\". See them with `typic sessions`."
        )),
        1 => Ok(matches.remove(0)),
        _ => Err(format!(
            "More than one chat starts with \"{prefix}\". Type a few more characters."
        )),
    }
}

/// Lists chats for a folder, newest first.
pub fn in_folder(client: &mut Client, folder: &str) -> Result<Vec<SessionInfo>, String> {
    let list: SessionListResult = call(client, Request::ListSessions)?;
    Ok(list
        .sessions
        .into_iter()
        .filter(|s| s.workspace == folder)
        .collect())
}

pub fn call<T: DeserializeOwned>(client: &mut Client, request: Request) -> Result<T, String> {
    let value = client.call(request).map_err(|e| e.to_string())?;
    serde_json::from_value(value).map_err(|e| format!("unexpected reply from the service: {e}"))
}

fn confirm(question: &str) -> bool {
    print!("{question} ");
    let _ = io::stdout().flush();
    let mut line = String::new();
    if io::stdin().lock().read_line(&mut line).unwrap_or(0) == 0 {
        return false;
    }
    matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

/// `typic doctor`: checks the things that commonly stop Typic from working.
pub fn doctor(socket: &Path) -> Result<(), String> {
    let config_path = crate::settings::path();
    println!("Typic doctor");
    println!("  version      {}", env!("CARGO_PKG_VERSION"));
    println!("  settings     {}", config_path.display());
    match typic_service::config::Config::load(None) {
        Ok(config) => {
            println!("  config       ok, {} provider(s)", config.providers.len());
            if config.providers.is_empty() {
                println!("               ! no providers are configured; run `typic setup`");
            }
        }
        Err(error) => println!("  config       ✕ {error}"),
    }
    let bwrap = std::env::var_os("PATH")
        .is_some_and(|paths| std::env::split_paths(&paths).any(|dir| dir.join("bwrap").is_file()));
    println!(
        "  sandbox      {}",
        if bwrap {
            "bubblewrap found"
        } else {
            "bwrap not found; commands will be off"
        }
    );
    match typic_protocol::client::Client::connect(socket, crate::CLIENT_NAME) {
        Ok((mut client, hello)) => {
            println!(
                "  service      running, protocol {}",
                hello.protocol_version
            );
            if let Ok(status) = client.call(Request::Status) {
                if let Ok(status) =
                    serde_json::from_value::<typic_protocol::wire::StatusResult>(status)
                {
                    println!(
                        "  turns        {} active, {} max",
                        status.active_turns, status.max_concurrent_turns
                    );
                    println!("  providers    {}", status.providers.join(", "));
                    println!("  sandbox      {}", status.sandbox);
                }
            }
        }
        Err(_) => println!("  service      not running (it starts with the next chat)"),
    }
    println!("\nLog: {}", typic_protocol::paths::log_path().display());
    Ok(())
}

/// `typic network`: shows what commands may reach on the network, or sets it. A running
/// service is stopped so the next one starts with the new mode.
pub fn network(socket: &Path, mode: Option<&str>) -> Result<(), String> {
    let path = crate::settings::path();
    match mode {
        None => {
            println!(
                "Commands may reach: {}",
                describe(&crate::settings::network_at(&path))
            );
            println!(
                "Change it with `typic network off`, `typic network trusted` or `typic network full`."
            );
            Ok(())
        }
        Some(mode) => {
            if !matches!(mode, "off" | "trusted" | "full") {
                return Err(format!(
                    "The network mode is off, trusted or full, not \"{mode}\"."
                ));
            }
            crate::settings::set_network_at(&path, mode)?;
            daemon::stop_if_running(socket)?;
            println!("Commands may now reach: {}", describe(mode));
            println!("The background service starts with this the next time Typic runs.");
            Ok(())
        }
    }
}

fn describe(mode: &str) -> &'static str {
    match mode {
        "trusted" => "only the trusted hosts (see allowed_hosts in the settings file)",
        "full" => "the whole network, as any program on this computer has it",
        _ => "nothing: commands have no network",
    }
}

/// `typic skills`: the skills a chat in this folder can load, and where each one comes from.
pub fn skills() -> Result<(), String> {
    let folder =
        std::env::current_dir().map_err(|e| format!("cannot find the folder you are in: {e}"))?;
    let user = typic_service::config::Config::default().skill_folders();
    let found = typic_core::skills::discover(&typic_core::skills::folders(&folder, &user));
    if found.is_empty() {
        println!(
            "No skills here. Put a folder with a SKILL.md file in .typic/skills, or in {}.",
            user.first()
                .map(|p| p.display().to_string())
                .unwrap_or_default()
        );
        return Ok(());
    }
    for skill in found {
        println!(
            "{}  {}",
            format::clean_terminal(&skill.name),
            format::clean_terminal(&skill.description)
        );
        println!(
            "    {}",
            format::clean_terminal(&skill.path.display().to_string())
        );
    }
    Ok(())
}

/// `typic audit <id>`: prints the structured tool and approval record for a chat.
pub fn audit(socket: &Path, prefix: Option<&String>) -> Result<(), String> {
    let prefix = prefix.ok_or("Which chat? Use `typic sessions` to see them.")?;
    let mut client = daemon::connect_or_start(socket)?;
    let session = find_one(&mut client, prefix)?;
    let result: typic_protocol::wire::AuditResult = call(
        &mut client,
        Request::Audit {
            session_id: session.id,
            limit: None,
        },
    )?;
    for record in result.records {
        println!(
            "{}",
            serde_json::to_string(&record).map_err(|e| e.to_string())?
        );
    }
    Ok(())
}
