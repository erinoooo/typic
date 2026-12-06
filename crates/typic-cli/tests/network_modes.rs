//! The three network modes, run for real. Each test starts commands inside the sandbox that try
//! to reach a server on this machine, then checks what they got. Trusted mode runs its relay as
//! this very program, so these tests use the built `typic` binary for it.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::thread;

use serde_json::json;
use typic_core::tools::sandbox::{self, Network, SandboxSettings};
use typic_core::tools::{ToolSettings, builtin};
use typic_core::{CancelToken, ToolContext};

const TYPIC: &str = env!("CARGO_BIN_EXE_typic");
const GREETING: &str = "hello from this machine";

/// A server on this machine that answers every request with the greeting.
fn greeting_server() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut buffer = [0u8; 1024];
            let _ = stream.read(&mut buffer);
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{GREETING}",
                GREETING.len()
            );
        }
    });
    port
}

/// The sandbox in the given network mode, or `None` where it or `curl` is not available.
fn sandbox_for(network: Network) -> Option<ToolSettings> {
    let program = sandbox::find_program("bwrap").filter(|p| sandbox::probe(p).is_ok())?;
    sandbox::find_program("curl")?;
    Some(ToolSettings {
        sandbox: SandboxSettings {
            program: Some(program),
            network,
            hidden: Vec::new(),
            relay: Some(PathBuf::from(TYPIC)),
            live: None,
        },
    })
}

fn run(settings: &ToolSettings, folder: &Path, command: &str) -> String {
    let tool = builtin("exec", settings).expect("commands are offered");
    let cancel = CancelToken::new();
    let context = ToolContext {
        workspace: folder,
        cancel: &cancel,
        undo: None,
        hidden: &[],
    };
    tool.invoke(&context, &json!({ "command": command }))
        .unwrap()
        .content
}

fn folder() -> tempdir::Folder {
    tempdir::Folder::new()
}

/// A scratch folder for the commands, removed afterwards.
mod tempdir {
    use std::path::{Path, PathBuf};

    pub struct Folder(PathBuf);

    impl Folder {
        pub fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "typic-network-test-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0)
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path.canonicalize().unwrap())
        }

        pub fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

/// Asks curl for `url` directly, bypassing any proxy, and reports its exit code. curl exits 7
/// when it cannot connect at all, which is what a sandbox without a route gives.
fn direct(url: &str) -> String {
    format!("curl --noproxy '*' -s -m 5 {url}; echo exit=$?")
}

#[test]
fn off_reaches_nothing_on_this_machine() {
    let Some(settings) = sandbox_for(Network::Off) else {
        return;
    };
    let port = greeting_server();
    let dir = folder();
    let output = run(
        &settings,
        dir.path(),
        &direct(&format!("http://127.0.0.1:{port}/")),
    );
    assert!(!output.contains(GREETING), "{output}");
    assert!(
        output.contains("exit=7"),
        "the connection must fail to connect: {output}"
    );
}

#[test]
fn full_reaches_this_machine_like_any_program() {
    let Some(settings) = sandbox_for(Network::Full) else {
        return;
    };
    let port = greeting_server();
    let dir = folder();
    let output = run(
        &settings,
        dir.path(),
        &direct(&format!("http://127.0.0.1:{port}/")),
    );
    assert!(output.contains(GREETING), "{output}");
}

#[test]
fn trusted_cannot_connect_directly_even_to_this_machine() {
    let hosts = vec!["localhost".to_owned()];
    let Some(settings) = sandbox_for(Network::Trusted { hosts }) else {
        return;
    };
    let port = greeting_server();
    let dir = folder();
    let output = run(
        &settings,
        dir.path(),
        &direct(&format!("http://127.0.0.1:{port}/")),
    );
    assert!(
        !output.contains(GREETING),
        "a direct connection must not get out: {output}"
    );
    assert!(
        output.contains("exit=7"),
        "it must fail to connect, not fail for another reason: {output}"
    );
}

#[test]
fn trusted_refuses_hosts_that_are_not_on_the_list() {
    let hosts = vec!["localhost".to_owned()];
    let Some(settings) = sandbox_for(Network::Trusted { hosts }) else {
        return;
    };
    let dir = folder();
    let output = run(
        &settings,
        dir.path(),
        "curl -s -m 10 -o /dev/null -w 'status=%{http_code}' http://example.org/",
    );
    assert!(output.contains("status=403"), "{output}");
    let body = run(&settings, dir.path(), "curl -s -m 10 http://example.org/");
    assert!(
        body.contains("trusted hosts"),
        "the reason is given to the command: {body}"
    );
    assert!(
        body.contains("example.org:80"),
        "the refusal names the host: {body}"
    );
}

#[test]
fn trusted_refuses_other_ports_even_on_a_listed_host() {
    let hosts = vec!["localhost".to_owned()];
    let Some(settings) = sandbox_for(Network::Trusted { hosts }) else {
        return;
    };
    let port = greeting_server();
    let dir = folder();
    let output = run(
        &settings,
        dir.path(),
        &format!("curl -s -m 10 http://localhost:{port}/"),
    );
    assert!(!output.contains(GREETING), "{output}");
    assert!(output.contains("not one of them"), "{output}");
}

#[test]
fn trusted_lets_a_listed_host_through_on_a_web_port() {
    let hosts = vec!["localhost".to_owned()];
    let Some(settings) = sandbox_for(Network::Trusted { hosts }) else {
        return;
    };
    let dir = folder();
    // Nothing is assumed to listen on port 80 here, so the answer may be an error from the
    // proxy about the connection. What matters is that the host itself was not refused.
    // The status code shows how far the request got: 403 would mean the proxy refused it,
    // while 502 or 200 mean it reached the connection step for the listed host.
    let output = run(
        &settings,
        dir.path(),
        "curl -s -m 10 -o /dev/null -w 'status=%{http_code}' http://localhost/",
    );
    assert!(
        output.contains("status=502") || output.contains("status=200"),
        "a listed host must reach the connection step: {output}"
    );
}
