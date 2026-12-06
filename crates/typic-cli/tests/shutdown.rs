//! The service must actually stop when a client asks it to, even while that client still holds
//! the connection open. This is exercised through the real binary and a real Unix socket.

#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use typic_protocol::client::Client;
use typic_protocol::wire::Request;

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "typic-shutdown-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Kills the service if a test fails before it has stopped.
struct Guard(Child);

impl Drop for Guard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn wait_for(mut ready: impl FnMut() -> bool, what: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !ready() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn a_shutdown_reply_stops_the_service_even_with_the_client_connected() {
    let scratch = Scratch::new();
    let config = scratch.path().join("config.toml");
    fs::write(&config, "[sandbox]\nenabled = false\n").unwrap();
    let socket = scratch.path().join("run/typic.sock");
    let child = Command::new(env!("CARGO_BIN_EXE_typic"))
        .arg("serve")
        .arg("--socket")
        .arg(&socket)
        .env("TYPIC_CONFIG", &config)
        .env("XDG_DATA_HOME", scratch.path().join("data"))
        .env("XDG_STATE_HOME", scratch.path().join("state"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start the service");
    let mut guard = Guard(child);

    wait_for(|| socket.exists(), "the socket");
    let (mut client, _) = loop {
        match Client::connect(&socket, "shutdown-test") {
            Ok(client) => break client,
            Err(_) if guard.0.try_wait().unwrap().is_none() => {
                thread::sleep(Duration::from_millis(25));
            }
            Err(error) => panic!("could not connect to the service: {error}"),
        }
    };

    client.call(Request::Shutdown).expect("shutdown reply");
    // Deliberately keep the connection alive: the service must not wait for the client to go.
    wait_for(
        || guard.0.try_wait().unwrap().is_some(),
        "the service to exit",
    );
    let status = guard.0.wait().unwrap();
    assert!(status.success(), "the service exited with {status}");
    assert!(!socket.exists(), "the socket was left behind");
    drop(client);
}
