mod common;

use std::io::Read;
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

use common::*;
use typic_core::{Mode, PermissionPolicy};
use typic_protocol::PROTOCOL_VERSION;
use typic_protocol::codes;
use typic_protocol::wire::{Request, SessionEvent};
use typic_service::server::Outbox;
use typic_service::service::Connection;

fn default_service(root: &std::path::Path) -> Arc<typic_service::Service> {
    build_service(root, PermissionPolicy::default(), Duration::from_secs(5))
}

#[test]
fn turn_streams_events_and_survives_a_restart() {
    let root = TempDir::new();
    let service = default_service(root.path());
    let client = TestClient::connect(&service, 4096);
    let id = create_session(&service, &client, "echo");
    call_ok(
        &service,
        &client,
        Request::Subscribe {
            session_id: id.clone(),
        },
    );
    call_ok(
        &service,
        &client,
        Request::SendMessage {
            session_id: id.clone(),
            text: "hello there".into(),
            attachments: Vec::new(),
        },
    );

    let events = client.read_until_turn_finished();
    assert_eq!(text_of(&events), "echo: hello there");
    assert_eq!(outcome_of(&events), "completed");
    assert!(matches!(events.first(), Some(SessionEvent::TurnStarted)));

    let history = call_ok(
        &service,
        &client,
        Request::GetHistory {
            session_id: id.clone(),
            offset: 0,
            limit: None,
        },
    );
    assert_eq!(history["total"], 2);

    // A new service over the same data directory must find the session on disk.
    let restarted = default_service(root.path());
    let fresh = TestClient::connect(&restarted, 16);
    let info = call_ok(
        &restarted,
        &fresh,
        Request::GetSession {
            session_id: id.clone(),
        },
    );
    assert_eq!(info["session"]["model"], "echo");
    let history = call_ok(
        &restarted,
        &fresh,
        Request::GetHistory {
            session_id: id.clone(),
            offset: 0,
            limit: None,
        },
    );
    assert_eq!(history["total"], 2);
}

#[test]
fn a_second_message_while_busy_is_rejected_and_cancel_stops_the_turn() {
    let root = TempDir::new();
    let service = default_service(root.path());
    let client = TestClient::connect(&service, 4096);
    let id = create_session(&service, &client, "slow");
    call_ok(
        &service,
        &client,
        Request::Subscribe {
            session_id: id.clone(),
        },
    );
    call_ok(
        &service,
        &client,
        Request::SendMessage {
            session_id: id.clone(),
            text: "work".into(),
            attachments: Vec::new(),
        },
    );
    client.read_until(|e| matches!(e, SessionEvent::TurnStarted));

    let rejected = call_err(
        &service,
        &client,
        Request::SendMessage {
            session_id: id.clone(),
            text: "again".into(),
            attachments: Vec::new(),
        },
    );
    assert_eq!(rejected.code, codes::BUSY);

    let cancel = call_ok(
        &service,
        &client,
        Request::Cancel {
            session_id: id.clone(),
        },
    );
    assert_eq!(cancel["cancelled"], true);

    let events = client.read_until_turn_finished();
    assert_eq!(outcome_of(&events), "cancelled");

    let history = call_ok(
        &service,
        &client,
        Request::GetHistory {
            session_id: id.clone(),
            offset: 0,
            limit: None,
        },
    );
    assert_eq!(history["total"], 1, "only the user message was committed");
}

#[test]
fn exec_waits_for_approval_and_runs_once_approved() {
    if !sandbox_available() {
        eprintln!("skipping: no sandbox on this machine");
        return;
    }
    let policy = PermissionPolicy::new(Mode::Allow, Mode::Ask, Mode::Ask);
    let root = TempDir::new();
    let service = build_service(root.path(), policy, Duration::from_secs(5));
    let client = TestClient::connect(&service, 4096);
    let id = create_session(&service, &client, "echo");
    call_ok(
        &service,
        &client,
        Request::Subscribe {
            session_id: id.clone(),
        },
    );
    call_ok(
        &service,
        &client,
        Request::SendMessage {
            session_id: id.clone(),
            text: r#"tool:exec {"command": "echo permitted"}"#.into(),
            attachments: Vec::new(),
        },
    );

    let before = client.read_until(|e| matches!(e, SessionEvent::PermissionRequested { .. }));
    let (request_id, capability, summary) = match before.last().unwrap() {
        SessionEvent::PermissionRequested {
            request_id,
            capability,
            summary,
            ..
        } => (*request_id, capability.clone(), summary.clone()),
        _ => unreachable!(),
    };
    assert_eq!(capability, "exec");
    assert!(summary.contains("echo permitted"));

    call_ok(
        &service,
        &client,
        Request::PermissionReply {
            session_id: id.clone(),
            request_id,
            allow: true,
            remember: false,
        },
    );

    let rest = client.read_until_turn_finished();
    let output = rest
        .iter()
        .find_map(|e| match e {
            SessionEvent::ToolCallFinished {
                is_error, output, ..
            } => Some((*is_error, output.clone())),
            _ => None,
        })
        .expect("tool did not finish");
    assert!(!output.0, "approved command should succeed");
    assert!(output.1.contains("permitted"));
    assert_eq!(outcome_of(&rest), "completed");
}

#[test]
fn a_client_that_arrives_while_a_question_is_open_is_asked_too() {
    let policy = PermissionPolicy::new(Mode::Allow, Mode::Ask, Mode::Ask);
    let root = TempDir::new();
    let service = build_service(root.path(), policy, Duration::from_secs(5));
    let first = TestClient::connect(&service, 4096);
    let id = create_session(&service, &first, "echo");
    call_ok(
        &service,
        &first,
        Request::Subscribe {
            session_id: id.clone(),
        },
    );
    call_ok(
        &service,
        &first,
        Request::SendMessage {
            session_id: id.clone(),
            text: r#"tool:write_file {"path": "late.txt", "content": "hello"}"#.into(),
            attachments: Vec::new(),
        },
    );
    let asked = first.read_until(|e| matches!(e, SessionEvent::PermissionRequested { .. }));
    let request_id = match asked.last().unwrap() {
        SessionEvent::PermissionRequested { request_id, .. } => *request_id,
        _ => unreachable!(),
    };

    // A second client, such as the page reopened in a browser, subscribes afterwards.
    let late = TestClient::connect(&service, 4096);
    call_ok(
        &service,
        &late,
        Request::Subscribe {
            session_id: id.clone(),
        },
    );
    let replayed = late.read_until(|e| matches!(e, SessionEvent::PermissionRequested { .. }));
    // The history can be read while the turn waits, up to where the turn began.
    let history = call_ok(
        &service,
        &late,
        Request::GetHistory {
            session_id: id.clone(),
            offset: 0,
            limit: None,
        },
    );
    assert_eq!(
        history["total"], 0,
        "nothing before this first turn: {history}"
    );
    assert!(
        matches!(replayed.last(), Some(SessionEvent::PermissionRequested { request_id: r, .. }) if *r == request_id),
        "{replayed:?}"
    );
    call_ok(
        &service,
        &late,
        Request::PermissionReply {
            session_id: id.clone(),
            request_id,
            allow: true,
            remember: false,
        },
    );
    let rest = first.read_until_turn_finished();
    assert_eq!(outcome_of(&rest), "completed");
    assert!(
        rest.iter().any(|e| matches!(
            e,
            SessionEvent::ToolCallFinished {
                is_error: false,
                ..
            }
        )),
        "the write ran once the late client allowed it: {rest:?}"
    );
}

#[test]
fn a_question_is_denied_promptly_when_the_last_client_leaves() {
    let policy = PermissionPolicy::new(Mode::Allow, Mode::Ask, Mode::Ask);
    let root = TempDir::new();
    let service = build_service(root.path(), policy, Duration::from_secs(30));
    let client = TestClient::connect(&service, 4096);
    let id = create_session(&service, &client, "echo");
    call_ok(
        &service,
        &client,
        Request::Subscribe {
            session_id: id.clone(),
        },
    );
    call_ok(
        &service,
        &client,
        Request::SendMessage {
            session_id: id.clone(),
            text: r#"tool:write_file {"path": "waiting.txt", "content": "x"}"#.into(),
            attachments: Vec::new(),
        },
    );
    let asked = client.read_until(|e| matches!(e, SessionEvent::PermissionRequested { .. }));
    assert!(
        matches!(asked.last(), Some(SessionEvent::PermissionRequested { .. })),
        "the question was asked"
    );

    // The last watcher goes away. The question must not hold the turn until the timeout.
    service.disconnect(&client.conn);
    let probe = TestClient::connect(&service, 16);
    let started = std::time::Instant::now();
    wait_until(|| {
        let info = call_ok(
            &service,
            &probe,
            Request::GetSession {
                session_id: id.clone(),
            },
        );
        !info["session"]["busy"].as_bool().unwrap_or(true)
    });
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "the turn waited for the permission timeout instead of denying"
    );

    let history = call_ok(
        &service,
        &probe,
        Request::GetHistory {
            session_id: id,
            offset: 0,
            limit: None,
        },
    );
    let tool = history["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == "tool")
        .expect("the tool call is answered");
    assert_eq!(tool["is_error"], true);
    assert_eq!(tool["content"], "permission was not granted");
}

#[test]
fn permission_is_denied_when_nobody_is_watching() {
    let policy = PermissionPolicy::new(Mode::Allow, Mode::Ask, Mode::Ask);
    let root = TempDir::new();
    let service = build_service(root.path(), policy, Duration::from_secs(30));
    let client = TestClient::connect(&service, 16);
    let id = create_session(&service, &client, "echo");
    // Deliberately not subscribed: the request must be denied without waiting.
    call_ok(
        &service,
        &client,
        Request::SendMessage {
            session_id: id.clone(),
            text: r#"tool:exec {"command": "echo nope"}"#.into(),
            attachments: Vec::new(),
        },
    );
    wait_until(|| {
        let info = call_ok(
            &service,
            &client,
            Request::GetSession {
                session_id: id.clone(),
            },
        );
        info["session"]["busy"] == false
    });

    let history = call_ok(
        &service,
        &client,
        Request::GetHistory {
            session_id: id.clone(),
            offset: 0,
            limit: None,
        },
    );
    let tool_result = history["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "tool")
        .expect("tool result recorded");
    assert_eq!(tool_result["is_error"], true);
    assert_eq!(tool_result["content"], "permission was not granted");
}

#[test]
fn unknown_permission_requests_are_not_found() {
    let root = TempDir::new();
    let service = default_service(root.path());
    let client = TestClient::connect(&service, 16);
    let id = create_session(&service, &client, "echo");
    call_ok(
        &service,
        &client,
        Request::Subscribe {
            session_id: id.clone(),
        },
    );
    let error = call_err(
        &service,
        &client,
        Request::PermissionReply {
            session_id: id,
            request_id: 999,
            allow: true,
            remember: false,
        },
    );
    assert_eq!(error.code, codes::NOT_FOUND);
}

#[test]
fn invalid_requests_get_stable_error_codes() {
    let root = TempDir::new();
    let service = default_service(root.path());
    let client = TestClient::connect(&service, 16);

    let error = call_err(
        &service,
        &client,
        Request::CreateSession {
            title: None,
            provider: Some("nope".into()),
            model: None,
            workspace: None,
        },
    );
    assert_eq!(error.code, codes::UNKNOWN_PROVIDER);

    let id = create_session(&service, &client, "echo");
    let error = call_err(
        &service,
        &client,
        Request::SendMessage {
            session_id: id.clone(),
            text: "   ".into(),
            attachments: Vec::new(),
        },
    );
    assert_eq!(error.code, codes::INVALID_REQUEST);

    let error = call_err(
        &service,
        &client,
        Request::SendMessage {
            session_id: "../escape".into(),
            text: "hi".into(),
            attachments: Vec::new(),
        },
    );
    assert_eq!(error.code, codes::INVALID_REQUEST);

    let error = call_err(
        &service,
        &client,
        Request::GetSession {
            session_id: "does-not-exist".into(),
        },
    );
    assert_eq!(error.code, codes::NOT_FOUND);

    let error = call_err(
        &service,
        &client,
        Request::Hello {
            protocol_version: PROTOCOL_VERSION + 1,
            client: "test".into(),
        },
    );
    assert_eq!(error.code, codes::VERSION_MISMATCH);
}

#[test]
fn history_is_paged() {
    let root = TempDir::new();
    let service = default_service(root.path());
    let client = TestClient::connect(&service, 4096);
    let id = create_session(&service, &client, "echo");
    call_ok(
        &service,
        &client,
        Request::Subscribe {
            session_id: id.clone(),
        },
    );
    for i in 0..3 {
        call_ok(
            &service,
            &client,
            Request::SendMessage {
                session_id: id.clone(),
                text: format!("turn {i}"),
                attachments: Vec::new(),
            },
        );
        client.read_until_turn_finished();
    }

    let first = call_ok(
        &service,
        &client,
        Request::GetHistory {
            session_id: id.clone(),
            offset: 0,
            limit: Some(4),
        },
    );
    assert_eq!(first["total"], 6);
    assert_eq!(first["messages"].as_array().unwrap().len(), 4);
    assert_eq!(first["next_offset"], 4);

    let second = call_ok(
        &service,
        &client,
        Request::GetHistory {
            session_id: id.clone(),
            offset: 4,
            limit: Some(4),
        },
    );
    assert_eq!(second["messages"].as_array().unwrap().len(), 2);
    assert!(second.get("next_offset").is_none());
}

#[test]
fn deleting_a_session_removes_it_everywhere() {
    let root = TempDir::new();
    let service = default_service(root.path());
    let client = TestClient::connect(&service, 16);
    let id = create_session(&service, &client, "echo");
    call_ok(
        &service,
        &client,
        Request::DeleteSession {
            session_id: id.clone(),
        },
    );

    let error = call_err(
        &service,
        &client,
        Request::GetSession {
            session_id: id.clone(),
        },
    );
    assert_eq!(error.code, codes::NOT_FOUND);
    let listed = call_ok(&service, &client, Request::ListSessions);
    assert!(listed["sessions"].as_array().unwrap().is_empty());
}

#[test]
fn a_client_that_stops_reading_is_disconnected_not_buffered_forever() {
    let root = TempDir::new();
    let service = default_service(root.path());
    let watcher = TestClient::connect(&service, 4096);
    let id = create_session(&service, &watcher, "echo");
    call_ok(
        &service,
        &watcher,
        Request::Subscribe {
            session_id: id.clone(),
        },
    );

    // A subscriber whose queue holds two frames and is never drained. Its receiving end
    // stays alive, so the queue fills rather than reporting a disconnect.
    let (socket, mut peer) = UnixStream::pair().unwrap();
    let (queue, _stalled_queue) = mpsc::sync_channel(2);
    let stalled = Connection::new(
        service.next_connection_id(),
        Arc::new(Outbox::new(
            queue,
            typic_protocol::client::Transport::Unix(socket),
            Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        )),
    );
    service
        .dispatch(
            &stalled,
            Request::Subscribe {
                session_id: id.clone(),
            },
        )
        .unwrap();

    let long_reply: String = (0..200).map(|i| format!("w{i} ")).collect();
    call_ok(
        &service,
        &watcher,
        Request::SendMessage {
            session_id: id.clone(),
            text: long_reply,
            attachments: Vec::new(),
        },
    );
    let events = watcher.read_until_turn_finished();
    assert_eq!(
        outcome_of(&events),
        "completed",
        "the turn must not stall on the slow reader"
    );

    peer.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut buf = [0u8; 16];
    let read = peer.read(&mut buf).expect("read from the stalled socket");
    assert_eq!(read, 0, "the stalled client's socket should be shut down");
}

#[test]
fn each_chat_works_in_the_folder_it_was_created_for() {
    let root = TempDir::new();
    let service = default_service(root.path());
    let client = TestClient::connect(&service, 16);

    let folder_a = root.path().join("project-a");
    let folder_b = root.path().join("project-b");
    std::fs::create_dir_all(&folder_a).unwrap();
    std::fs::create_dir_all(&folder_b).unwrap();
    std::fs::write(folder_a.join("notes.txt"), "from A").unwrap();

    let created_a = call_ok(
        &service,
        &client,
        Request::CreateSession {
            title: None,
            provider: Some("echo".into()),
            model: None,
            workspace: Some(folder_a.display().to_string()),
        },
    );
    let created_b = call_ok(
        &service,
        &client,
        Request::CreateSession {
            title: None,
            provider: Some("echo".into()),
            model: None,
            workspace: Some(folder_b.display().to_string()),
        },
    );
    let id_a = created_a["session"]["id"].as_str().unwrap().to_owned();
    let id_b = created_b["session"]["id"].as_str().unwrap().to_owned();
    assert_eq!(
        created_a["session"]["workspace"],
        folder_a.canonicalize().unwrap().display().to_string()
    );

    // The file exists only in folder A, so the same request succeeds there and fails in B.
    let read = |id: &str| {
        call_ok(
            &service,
            &client,
            Request::SendMessage {
                session_id: id.to_owned(),
                text: r#"tool:read_file {"path": "notes.txt"}"#.into(),
                attachments: Vec::new(),
            },
        );
        wait_until(|| {
            let info = call_ok(
                &service,
                &client,
                Request::GetSession {
                    session_id: id.to_owned(),
                },
            );
            info["session"]["busy"] == false
        });
        call_ok(
            &service,
            &client,
            Request::GetHistory {
                session_id: id.to_owned(),
                offset: 0,
                limit: None,
            },
        )
    };
    let history_a = read(&id_a);
    let tool_a = history_a["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "tool")
        .unwrap()
        .clone();
    assert_eq!(tool_a["is_error"], false, "{tool_a}");
    let history_b = read(&id_b);
    let tool_b = history_b["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "tool")
        .unwrap()
        .clone();
    assert_eq!(tool_b["is_error"], true, "{tool_b}");
}

#[test]
fn a_missing_folder_is_refused_when_starting_a_chat() {
    let root = TempDir::new();
    let service = default_service(root.path());
    let client = TestClient::connect(&service, 16);
    let error = call_err(
        &service,
        &client,
        Request::CreateSession {
            title: None,
            provider: Some("echo".into()),
            model: None,
            workspace: Some(root.path().join("no-such-folder").display().to_string()),
        },
    );
    assert_eq!(error.code, codes::INVALID_REQUEST);
    assert!(error.message.contains("does not exist"));
}

#[test]
fn remembered_approval_covers_later_actions_in_the_same_chat() {
    let policy = PermissionPolicy::new(Mode::Allow, Mode::Ask, Mode::Ask);
    let root = TempDir::new();
    let service = build_service(root.path(), policy, Duration::from_secs(5));
    let client = TestClient::connect(&service, 4096);
    let id = create_session(&service, &client, "echo");
    call_ok(
        &service,
        &client,
        Request::Subscribe {
            session_id: id.clone(),
        },
    );

    call_ok(
        &service,
        &client,
        Request::SendMessage {
            session_id: id.clone(),
            text: r#"tool:exec {"command": "echo first"}"#.into(),
            attachments: Vec::new(),
        },
    );
    let before = client.read_until(|e| matches!(e, SessionEvent::PermissionRequested { .. }));
    let request_id = match before.last().unwrap() {
        SessionEvent::PermissionRequested { request_id, .. } => *request_id,
        _ => unreachable!(),
    };
    call_ok(
        &service,
        &client,
        Request::PermissionReply {
            session_id: id.clone(),
            request_id,
            allow: true,
            remember: true,
        },
    );
    client.read_until_turn_finished();

    // The second command runs without asking again.
    call_ok(
        &service,
        &client,
        Request::SendMessage {
            session_id: id.clone(),
            text: r#"tool:exec {"command": "echo second"}"#.into(),
            attachments: Vec::new(),
        },
    );
    let rest = client.read_until_turn_finished();
    assert!(
        !rest
            .iter()
            .any(|e| matches!(e, SessionEvent::PermissionRequested { .. })),
        "a remembered approval must not prompt again"
    );
    assert_eq!(outcome_of(&rest), "completed");
}

#[test]
fn shutdown_is_recorded_for_the_server_to_act_on() {
    let root = TempDir::new();
    let service = default_service(root.path());
    let client = TestClient::connect(&service, 16);
    assert!(!service.shutdown_requested());
    call_ok(&service, &client, Request::Shutdown);
    assert!(service.shutdown_requested());
}

#[test]
fn reasoning_and_timing_reach_subscribers_and_history() {
    let root = TempDir::new();
    let service = default_service(root.path());
    let client = TestClient::connect(&service, 4096);
    let id = create_session(&service, &client, "echo");
    call_ok(
        &service,
        &client,
        Request::Subscribe {
            session_id: id.clone(),
        },
    );
    call_ok(
        &service,
        &client,
        Request::SendMessage {
            session_id: id.clone(),
            text: "think about it".into(),
            attachments: Vec::new(),
        },
    );
    let events = client.read_until_turn_finished();
    let reasoning: String = events
        .iter()
        .filter_map(|e| match e {
            SessionEvent::ReasoningDelta { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(reasoning.starts_with("(demo)"), "{reasoning}");
    assert!(
        events
            .iter()
            .any(|e| matches!(e, SessionEvent::ModelCall { total_ms, .. } if *total_ms < 60_000))
    );

    let history = call_ok(
        &service,
        &client,
        Request::GetHistory {
            session_id: id.clone(),
            offset: 0,
            limit: None,
        },
    );
    let assistant = &history["messages"][1];
    assert_eq!(assistant["role"], "assistant");
    assert!(
        assistant["reasoning"]
            .as_str()
            .unwrap()
            .starts_with("(demo)")
    );
    assert!(assistant["stats"]["total_ms"].is_number());
    assert_eq!(
        assistant["stats"]["estimated"], true,
        "the demo reports no usage, so counts are estimated"
    );
}

#[test]
fn chats_cannot_be_started_in_the_root_of_the_disk() {
    let root = TempDir::new();
    let service = default_service(root.path());
    let client = TestClient::connect(&service, 16);
    let error = call_err(
        &service,
        &client,
        Request::CreateSession {
            title: None,
            provider: Some("echo".into()),
            model: None,
            workspace: Some("/".into()),
        },
    );
    assert_eq!(error.code, codes::INVALID_REQUEST);
    assert!(error.message.contains("root of the disk"));
}

#[test]
fn blocked_commands_are_refused_without_ever_asking() {
    let policy = PermissionPolicy::new(Mode::Allow, Mode::Ask, Mode::Ask);
    let root = TempDir::new();
    let service = build_service(root.path(), policy, Duration::from_secs(5));
    let client = TestClient::connect(&service, 4096);
    let id = create_session(&service, &client, "echo");
    call_ok(
        &service,
        &client,
        Request::Subscribe {
            session_id: id.clone(),
        },
    );
    call_ok(
        &service,
        &client,
        Request::SendMessage {
            session_id: id.clone(),
            text: r#"tool:exec {"command": "sudo rm -rf /"}"#.into(),
            attachments: Vec::new(),
        },
    );
    let events = client.read_until_turn_finished();
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, SessionEvent::PermissionRequested { .. })),
        "a blocked command must not be offered for approval"
    );
    let refusal = events.iter().find_map(|e| match e {
        SessionEvent::ToolCallFinished {
            output,
            is_error: true,
            ..
        } => Some(output.clone()),
        _ => None,
    });
    assert!(refusal.unwrap().starts_with("blocked: "));
}

#[test]
fn undo_with_nothing_to_undo_says_so() {
    let root = TempDir::new();
    let service = default_service(root.path());
    let client = TestClient::connect(&service, 64);
    let id = create_session(&service, &client, "echo");
    let result = call_ok(&service, &client, Request::Undo { session_id: id });
    assert!(result["path"].is_null(), "{result}");
}

#[test]
fn a_chat_is_named_by_its_first_message_and_can_be_searched() {
    let root = TempDir::new();
    let service = default_service(root.path());
    let client = TestClient::connect(&service, 4096);
    let id = create_session(&service, &client, "echo");
    call_ok(
        &service,
        &client,
        Request::Subscribe {
            session_id: id.clone(),
        },
    );
    call_ok(
        &service,
        &client,
        Request::SendMessage {
            session_id: id.clone(),
            text: "Plan the release notes".into(),
            attachments: Vec::new(),
        },
    );
    client.read_until_turn_finished();

    let listed = call_ok(&service, &client, Request::ListSessions);
    assert_eq!(
        listed["sessions"][0]["title"], "Plan the release notes",
        "{listed}"
    );
    let info = call_ok(
        &service,
        &client,
        Request::GetSession {
            session_id: id.clone(),
        },
    );
    assert_eq!(
        info["session"]["title"], "Plan the release notes",
        "a loaded chat must report the title it just acquired"
    );
    let found = call_ok(
        &service,
        &client,
        Request::SearchChats {
            query: "RELEASE".into(),
        },
    );
    assert_eq!(found["hits"][0]["session_id"], id, "{found}");
    let none = call_ok(
        &service,
        &client,
        Request::SearchChats {
            query: "zebra".into(),
        },
    );
    assert!(none["hits"].as_array().unwrap().is_empty());
}

#[test]
fn a_turn_can_be_rewound_and_the_history_is_gone() {
    let root = TempDir::new();
    let service = default_service(root.path());
    let client = TestClient::connect(&service, 4096);
    let id = create_session(&service, &client, "echo");
    call_ok(
        &service,
        &client,
        Request::Subscribe {
            session_id: id.clone(),
        },
    );
    call_ok(
        &service,
        &client,
        Request::SendMessage {
            session_id: id.clone(),
            text: "remember this".into(),
            attachments: Vec::new(),
        },
    );
    client.read_until_turn_finished();
    let history = call_ok(
        &service,
        &client,
        Request::GetHistory {
            session_id: id.clone(),
            offset: 0,
            limit: None,
        },
    );
    assert_eq!(history["total"], 2);

    let rewind = call_ok(
        &service,
        &client,
        Request::RewindSession {
            session_id: id.clone(),
            message_index: None,
            files: false,
        },
    );
    assert_eq!(rewind["to_message"], 0);
    let history = call_ok(
        &service,
        &client,
        Request::GetHistory {
            session_id: id.clone(),
            offset: 0,
            limit: None,
        },
    );
    assert_eq!(history["total"], 0, "the whole turn was removed");
}

#[test]
fn plan_mode_model_and_title_changes_are_visible_and_persistent() {
    let root = TempDir::new();
    let service = default_service(root.path());
    let client = TestClient::connect(&service, 4096);
    let id = create_session(&service, &client, "echo");
    call_ok(
        &service,
        &client,
        Request::Subscribe {
            session_id: id.clone(),
        },
    );
    call_ok(
        &service,
        &client,
        Request::SendMessage {
            session_id: id.clone(),
            text: r#"tool:update_plan {"steps":[{"step":"read","status":"completed"},{"step":"edit","status":"in_progress"}]}"#.into(),
            attachments: Vec::new(),
},
    );
    let events = client.read_until_turn_finished();
    assert!(events.iter().any(|event| matches!(
        event,
        SessionEvent::PlanUpdated { steps } if steps.len() == 2
    )));

    let info = call_ok(
        &service,
        &client,
        Request::RenameSession {
            session_id: id.clone(),
            title: "named".into(),
        },
    );
    assert_eq!(info["session"]["title"], "named");
    let info = call_ok(
        &service,
        &client,
        Request::SetSessionMode {
            session_id: id.clone(),
            mode: "plan".into(),
        },
    );
    assert_eq!(info["session"]["mode"], "plan");
    assert_eq!(info["session"]["plan"].as_array().unwrap().len(), 2);
    let info = call_ok(
        &service,
        &client,
        Request::SetSessionModel {
            session_id: id.clone(),
            provider: "echo".into(),
            model: "other".into(),
        },
    );
    assert_eq!(info["session"]["model"], "other");
}

#[test]
fn a_research_subagent_runs_in_its_own_session() {
    let root = TempDir::new();
    let service = default_service(root.path());
    let client = TestClient::connect(&service, 4096);
    let id = create_session(&service, &client, "echo");
    call_ok(
        &service,
        &client,
        Request::Subscribe {
            session_id: id.clone(),
        },
    );
    call_ok(
        &service,
        &client,
        Request::SendMessage {
            session_id: id.clone(),
            text: r#"tool:task {"description":"look around","prompt":"find the readme"}"#.into(),
            attachments: Vec::new(),
        },
    );
    let events = client.read_until_turn_finished();
    let output = events
        .iter()
        .find_map(|event| match event {
            SessionEvent::ToolCallFinished { output, .. } => Some(output.clone()),
            _ => None,
        })
        .expect("the task tool returned");
    assert!(output.contains("Subagent result"), "{output}");
    let list = call_ok(&service, &client, Request::ListSessions);
    let sessions = list["sessions"].as_array().unwrap();
    assert!(
        sessions.iter().any(|session| session["parent_id"] == id),
        "the child session is visible"
    );
}

#[test]
fn a_chat_can_be_forked_without_touching_the_original() {
    let root = TempDir::new();
    let service = default_service(root.path());
    let client = TestClient::connect(&service, 4096);
    let id = create_session(&service, &client, "echo");
    call_ok(
        &service,
        &client,
        Request::Subscribe {
            session_id: id.clone(),
        },
    );
    call_ok(
        &service,
        &client,
        Request::SendMessage {
            session_id: id.clone(),
            text: "shared history".into(),
            attachments: Vec::new(),
        },
    );
    client.read_until_turn_finished();
    let fork = call_ok(
        &service,
        &client,
        Request::ForkSession {
            session_id: id.clone(),
            title: Some("branch".into()),
        },
    );
    let fork_id = fork["session"]["id"].as_str().unwrap();
    assert_ne!(fork_id, id);
    assert_eq!(fork["session"]["parent_id"], id);
    let history = call_ok(
        &service,
        &client,
        Request::GetHistory {
            session_id: fork_id.to_owned(),
            offset: 0,
            limit: None,
        },
    );
    assert_eq!(history["total"], 2);
    let original = call_ok(
        &service,
        &client,
        Request::GetHistory {
            session_id: id.clone(),
            offset: 0,
            limit: None,
        },
    );
    assert_eq!(original["total"], 2);
}

#[test]
fn an_image_attachment_is_read_into_the_message() {
    let root = TempDir::new();
    let service = default_service(root.path());
    let client = TestClient::connect(&service, 4096);
    let id = create_session(&service, &client, "echo");
    std::fs::write(root.path().join("ws/shot.png"), [0x89, b'P', b'N', b'G']).unwrap();
    call_ok(
        &service,
        &client,
        Request::Subscribe {
            session_id: id.clone(),
        },
    );
    call_ok(
        &service,
        &client,
        Request::SendMessage {
            session_id: id.clone(),
            text: "look".into(),
            attachments: vec![typic_protocol::wire::Attachment {
                path: "shot.png".into(),
            }],
        },
    );
    let events = client.read_until_turn_finished();
    assert_eq!(outcome_of(&events), "completed");
    let history = call_ok(
        &service,
        &client,
        Request::GetHistory {
            session_id: id,
            offset: 0,
            limit: None,
        },
    );
    let user = &history["messages"][0];
    assert_eq!(user["attachments"][0]["name"], "shot.png");
    assert_eq!(user["attachments"][0]["mime"], "image/png");
}

#[test]
fn a_rewind_can_be_redone() {
    let root = TempDir::new();
    let service = default_service(root.path());
    let client = TestClient::connect(&service, 4096);
    let id = create_session(&service, &client, "echo");
    call_ok(
        &service,
        &client,
        Request::Subscribe {
            session_id: id.clone(),
        },
    );
    call_ok(
        &service,
        &client,
        Request::SendMessage {
            session_id: id.clone(),
            text: "bring me back".into(),
            attachments: Vec::new(),
        },
    );
    client.read_until_turn_finished();
    call_ok(
        &service,
        &client,
        Request::RewindSession {
            session_id: id.clone(),
            message_index: None,
            files: false,
        },
    );
    let history = call_ok(
        &service,
        &client,
        Request::GetHistory {
            session_id: id.clone(),
            offset: 0,
            limit: None,
        },
    );
    assert_eq!(history["total"], 0);
    let redo = call_ok(
        &service,
        &client,
        Request::RedoSession {
            session_id: id.clone(),
        },
    );
    assert_eq!(redo["restored_messages"], 2);
    let history = call_ok(
        &service,
        &client,
        Request::GetHistory {
            session_id: id,
            offset: 0,
            limit: None,
        },
    );
    assert_eq!(history["total"], 2);
}

#[test]
fn a_background_job_can_be_read_after_the_turn() {
    let root = TempDir::new();
    let service = build_service(
        root.path(),
        PermissionPolicy::new(Mode::Allow, Mode::Allow, Mode::Allow),
        Duration::from_secs(5),
    );
    let client = TestClient::connect(&service, 4096);
    let id = create_session(&service, &client, "echo");
    call_ok(
        &service,
        &client,
        Request::Subscribe {
            session_id: id.clone(),
        },
    );
    call_ok(
        &service,
        &client,
        Request::SendMessage {
            session_id: id.clone(),
            text: r#"tool:exec_background {"command":"echo background-ok","timeout_secs":5}"#
                .into(),
            attachments: Vec::new(),
        },
    );
    let events = client.read_until_turn_finished();
    let output = events
        .iter()
        .find_map(|event| match event {
            SessionEvent::ToolCallFinished { output, .. } => Some(output.clone()),
            _ => None,
        })
        .expect("job start result");
    assert!(output.contains("job-1"), "{output}");
    std::thread::sleep(Duration::from_millis(500));
    call_ok(
        &service,
        &client,
        Request::SendMessage {
            session_id: id,
            text: r#"tool:job_output {"id":"job-1"}"#.into(),
            attachments: Vec::new(),
        },
    );
    let events = client.read_until_turn_finished();
    let output = events
        .iter()
        .find_map(|event| match event {
            SessionEvent::ToolCallFinished { output, .. } => Some(output.clone()),
            _ => None,
        })
        .unwrap();
    assert!(output.contains("completed"), "{output}");
    assert!(output.contains("background-ok"), "{output}");
}

#[test]
fn a_rewind_and_redo_restore_files_too() {
    let root = TempDir::new();
    let service = build_service(
        root.path(),
        PermissionPolicy::new(Mode::Allow, Mode::Allow, Mode::Allow),
        Duration::from_secs(5),
    );
    let client = TestClient::connect(&service, 4096);
    let id = create_session(&service, &client, "echo");
    call_ok(
        &service,
        &client,
        Request::Subscribe {
            session_id: id.clone(),
        },
    );
    call_ok(
        &service,
        &client,
        Request::SendMessage {
            session_id: id.clone(),
            text: r#"tool:write_file {"path":"made.txt","content":"hello"}"#.into(),
            attachments: Vec::new(),
        },
    );
    client.read_until_turn_finished();
    assert_eq!(
        std::fs::read_to_string(root.path().join("ws/made.txt")).unwrap(),
        "hello"
    );
    call_ok(
        &service,
        &client,
        Request::RewindSession {
            session_id: id.clone(),
            message_index: None,
            files: true,
        },
    );
    assert!(!root.path().join("ws/made.txt").exists());
    call_ok(&service, &client, Request::RedoSession { session_id: id });
    assert_eq!(
        std::fs::read_to_string(root.path().join("ws/made.txt")).unwrap(),
        "hello"
    );
}

#[test]
fn an_unused_session_is_not_listed_and_gets_a_prompt_title() {
    let root = TempDir::new();
    let service = default_service(root.path());
    let client = TestClient::connect(&service, 4096);
    let id = create_session(&service, &client, "echo");
    let list = call_ok(&service, &client, Request::ListSessions);
    assert!(
        !list["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|session| session["id"] == id),
        "an empty placeholder is hidden"
    );
    call_ok(
        &service,
        &client,
        Request::Subscribe {
            session_id: id.clone(),
        },
    );
    call_ok(
        &service,
        &client,
        Request::SendMessage {
            session_id: id.clone(),
            text: "Fix the login redirect".into(),
            attachments: Vec::new(),
        },
    );
    client.read_until_turn_finished();
    let list = call_ok(&service, &client, Request::ListSessions);
    let session = list["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|session| session["id"] == id)
        .expect("used session is listed");
    assert_eq!(session["title"], "Fix the login redirect");

    // A second turn must not erase the title again.
    call_ok(
        &service,
        &client,
        Request::SendMessage {
            session_id: id.clone(),
            text: "and the callback".into(),
            attachments: Vec::new(),
        },
    );
    client.read_until_turn_finished();
    let list = call_ok(&service, &client, Request::ListSessions);
    let session = list["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|session| session["id"] == id)
        .expect("used session is still listed");
    assert_eq!(session["title"], "Fix the login redirect");
}

#[test]
fn a_session_whose_title_was_erased_is_recovered_from_its_first_prompt() {
    let root = TempDir::new();
    let service = default_service(root.path());
    let client = TestClient::connect(&service, 4096);
    let id = create_session(&service, &client, "echo");
    call_ok(
        &service,
        &client,
        Request::Subscribe {
            session_id: id.clone(),
        },
    );
    call_ok(
        &service,
        &client,
        Request::SendMessage {
            session_id: id.clone(),
            text: "Recover this title".into(),
            attachments: Vec::new(),
        },
    );
    client.read_until_turn_finished();

    // Simulate an older session whose header title was erased by the stale-metadata bug.
    let path = root.path().join("data").join(format!("{id}.jsonl"));
    let text = std::fs::read_to_string(&path).unwrap();
    let mut lines = text.lines();
    let mut meta: serde_json::Value = serde_json::from_str(lines.next().unwrap()).unwrap();
    meta["meta"]["title"] = serde_json::Value::Null;
    let mut rewritten = serde_json::to_string(&meta).unwrap();
    rewritten.push('\n');
    for line in lines {
        rewritten.push_str(line);
        rewritten.push('\n');
    }
    std::fs::write(&path, rewritten).unwrap();

    let list = call_ok(&service, &client, Request::ListSessions);
    let session = list["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|session| session["id"] == id)
        .expect("the recovered session is listed");
    assert_eq!(session["title"], "Recover this title");
}
