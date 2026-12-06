//! End-to-end tests over a real Unix socket, using the public client library.

mod common;

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::thread;
use std::time::Duration;

use common::{TempDir, build_service};
use typic_core::PermissionPolicy;
use typic_protocol::PROTOCOL_VERSION;
use typic_protocol::client::Client;
use typic_protocol::wire::{Request, ServerFrame, SessionEvent};

/// Binds a socket in a private directory and serves it on a background thread.
fn start_server(root: &std::path::Path) -> PathBuf {
    let dir = root.join("run");
    fs::create_dir_all(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    let path = dir.join("typic.sock");
    let listener = UnixListener::bind(&path).unwrap();
    let service = build_service(root, PermissionPolicy::default(), Duration::from_secs(5));
    thread::spawn(move || {
        let _ = typic_service::server::serve(service, listener, 8);
    });
    path
}

#[test]
fn full_turn_over_the_socket() {
    let root = TempDir::new();
    let path = start_server(root.path());

    let (mut client, hello) = Client::connect(&path, "socket-test").unwrap();
    assert_eq!(hello.protocol_version, PROTOCOL_VERSION);

    let created = client
        .call(Request::CreateSession {
            title: Some("socket".into()),
            provider: Some("echo".into()),
            model: None,
            workspace: None,
        })
        .unwrap();
    let id = created["session"]["id"].as_str().unwrap().to_owned();
    client
        .call(Request::Subscribe {
            session_id: id.clone(),
        })
        .unwrap();
    client
        .call(Request::SendMessage {
            session_id: id.clone(),
            text: "over the wire".into(),
            attachments: Vec::new(),
        })
        .unwrap();

    let mut text = String::new();
    loop {
        match client
            .next_frame()
            .unwrap()
            .expect("connection stayed open")
        {
            ServerFrame::Event {
                event: SessionEvent::TextDelta { text: chunk },
                ..
            } => text.push_str(&chunk),
            ServerFrame::Event {
                event: SessionEvent::TurnFinished { outcome, .. },
                ..
            } => {
                assert_eq!(outcome, "completed");
                break;
            }
            _ => {}
        }
    }
    assert_eq!(text, "echo: over the wire");
}

#[test]
fn two_clients_watch_the_same_session() {
    let root = TempDir::new();
    let path = start_server(root.path());

    let (mut writer, _) = Client::connect(&path, "writer").unwrap();
    let (mut watcher, _) = Client::connect(&path, "watcher").unwrap();
    let created = writer
        .call(Request::CreateSession {
            title: None,
            provider: Some("echo".into()),
            model: None,
            workspace: None,
        })
        .unwrap();
    let id = created["session"]["id"].as_str().unwrap().to_owned();
    writer
        .call(Request::Subscribe {
            session_id: id.clone(),
        })
        .unwrap();
    watcher
        .call(Request::Subscribe {
            session_id: id.clone(),
        })
        .unwrap();

    writer
        .call(Request::SendMessage {
            session_id: id.clone(),
            text: "shared".into(),
            attachments: Vec::new(),
        })
        .unwrap();

    for client in [&mut writer, &mut watcher] {
        let mut finished = false;
        while let Some(frame) = client.next_frame().unwrap() {
            if matches!(
                frame,
                ServerFrame::Event {
                    event: SessionEvent::TurnFinished { .. },
                    ..
                }
            ) {
                finished = true;
                break;
            }
        }
        assert!(finished, "every subscriber sees the turn finish");
    }
}

#[test]
fn requests_before_hello_are_refused_and_the_connection_closed() {
    let root = TempDir::new();
    let path = start_server(root.path());

    let mut raw = UnixStream::connect(&path).unwrap();
    raw.write_all(b"{\"id\":1,\"method\":\"status\"}\n")
        .unwrap();
    let mut reader = BufReader::new(raw);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let frame: ServerFrame = serde_json::from_str(line.trim()).unwrap();
    match frame {
        ServerFrame::Response {
            error: Some(error), ..
        } => assert_eq!(error.code, typic_protocol::codes::HANDSHAKE_REQUIRED),
        other => panic!("unexpected frame: {other:?}"),
    }
    line.clear();
    assert_eq!(
        reader.read_line(&mut line).unwrap(),
        0,
        "connection should close"
    );
}

#[test]
fn malformed_json_gets_an_error_and_the_connection_survives() {
    let root = TempDir::new();
    let path = start_server(root.path());
    let (mut client, _) = Client::connect(&path, "fuzzy").unwrap();

    // Write garbage directly on the socket, alongside the client's own connection.
    let mut raw = UnixStream::connect(&path).unwrap();
    raw.write_all(b"this is not json\n").unwrap();
    let mut reader = BufReader::new(raw.try_clone().unwrap());
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    assert!(line.contains("malformed frame"), "got: {line}");

    // The well-behaved client is unaffected.
    let status = client.call(Request::Status).unwrap();
    assert_eq!(status["protocol_version"], PROTOCOL_VERSION);
}
