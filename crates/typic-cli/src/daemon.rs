//! Finding, starting and stopping the background service.
//!
//! Users never run the service themselves. The first `typic` that needs it starts it in
//! the background, and it keeps running after that, so chats resume instantly.

use std::env;
use std::fs::{self, DirBuilder, OpenOptions, Permissions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use typic_protocol::client::{Client, ClientError};
use typic_protocol::paths::log_path;
use typic_protocol::wire::Request;
use typic_protocol::{PROTOCOL_VERSION, codes};
use typic_service::config::Config;
use typic_service::{Service, server};

use crate::CLIENT_NAME;

const STARTUP_TIMEOUT: Duration = Duration::from_secs(10);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

/// Connects to the service, starting it in the background first if it is not running.
pub fn connect_or_start(socket: &Path) -> Result<Client, String> {
    match Client::connect(socket, CLIENT_NAME) {
        Ok((client, _)) => return Ok(client),
        Err(error) if !is_not_running(&error) => return Err(explain(error)),
        Err(_) => {}
    }

    let mut child = start_background(socket)?;
    let deadline = Instant::now() + STARTUP_TIMEOUT;
    loop {
        match Client::connect(socket, CLIENT_NAME) {
            Ok((client, _)) => return Ok(client),
            Err(error) if !is_not_running(&error) => return Err(explain(error)),
            Err(_) => {}
        }
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            return Err(startup_failed(&format!(
                "it stopped right away: {}",
                describe_status(status)
            )));
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(startup_failed("it did not get ready in time"));
        }
        thread::sleep(Duration::from_millis(100));
    }
}

/// Stops the service if it is running. Returns whether it was.
pub fn stop_if_running(socket: &Path) -> Result<bool, String> {
    match Client::connect(socket, CLIENT_NAME) {
        Ok((mut client, _)) => {
            match client.call(Request::Shutdown) {
                Ok(_) | Err(ClientError::Closed) => {}
                Err(error) => return Err(explain(error)),
            }
            if !wait_until_stopped(socket) {
                return Err(format!(
                    "Typic was asked to stop but is still listening on {}.",
                    socket.display()
                ));
            }
            Ok(true)
        }
        Err(error) if is_not_running(&error) => Ok(false),
        Err(error) => Err(explain(error)),
    }
}

/// `typic stop`.
pub fn stop(socket: &Path) -> Result<(), String> {
    if stop_if_running(socket)? {
        println!("Typic has stopped. Your chats are saved.");
    } else {
        println!("Typic is not running.");
    }
    Ok(())
}

/// `typic serve`: runs the service in the foreground. Useful for service managers, logs, and
/// debugging. Normal use does not need it.
pub fn serve(socket: &Path) -> Result<(), String> {
    serve_with(socket, None, None)
}

/// `typic serve --listen ADDR --token-file PATH`: also accept authenticated TCP clients.
pub fn serve_with(
    socket: &Path,
    listen: Option<String>,
    token_file: Option<PathBuf>,
) -> Result<(), String> {
    let config = Config::load(None).map_err(|e| e.to_string())?;
    let max_connections = config.max_connections;
    let options = config.service_options().map_err(|e| e.to_string())?;
    let service =
        Arc::new(Service::new(options).map_err(|e| format!("cannot start the service: {e}"))?);
    let listener = bind(socket)?;
    eprintln!(
        "typic: service ready at {} (protocol {PROTOCOL_VERSION})",
        socket.display()
    );
    let Some(address) = listen else {
        return server::serve(service, listener, max_connections).map_err(|e| e.to_string());
    };
    let token = read_or_create_token(token_file.as_deref())?;
    let tcp = std::net::TcpListener::bind(&address)
        .map_err(|e| format!("cannot listen on {address}: {e}"))?;
    eprintln!("typic: remote clients may connect to {address}");
    let shown_token = token_file.clone().unwrap_or_else(default_token_path);
    eprintln!("typic: bearer token is in {}", shown_token.display());
    if !address.starts_with("127.")
        && !address.starts_with("localhost")
        && !address.starts_with("[::1]")
    {
        eprintln!(
            "typic: warning: this listener is reachable off this computer; use a firewall or tunnel"
        );
    }
    let unix_service = Arc::clone(&service);
    thread::spawn(move || {
        if let Err(error) = server::serve(unix_service, listener, max_connections) {
            eprintln!("typic: Unix listener stopped: {error}");
        }
    });
    server::serve_tcp(service, tcp, token, max_connections).map_err(|e| e.to_string())
}

fn default_token_path() -> PathBuf {
    crate::settings::path()
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("remote-token")
}

fn read_or_create_token(path: Option<&Path>) -> Result<String, String> {
    let path = path
        .map(Path::to_path_buf)
        .unwrap_or_else(default_token_path);
    if let Ok(token) = fs::read_to_string(&path) {
        let token = token.trim().to_owned();
        if token.len() >= 16 {
            return Ok(token);
        }
    }
    let mut bytes = [0u8; 24];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut file| std::io::Read::read_exact(&mut file, &mut bytes))
        .map_err(|e| format!("cannot make a remote token: {e}"))?;
    let token: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
        .open(&path)
        .and_then(|mut file| std::io::Write::write_all(&mut file, token.as_bytes()))
        .map_err(|e| format!("cannot write the remote token: {e}"))?;
    Ok(token)
}

fn is_not_running(error: &ClientError) -> bool {
    matches!(
        error,
        ClientError::Connect { source, .. }
            if matches!(
                source.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            )
    )
}

/// Turns a client error into a sentence a person can act on.
fn explain(error: ClientError) -> String {
    match error {
        ClientError::Remote { code, message } if code == codes::VERSION_MISMATCH => format!(
            "The background service is from a different version of Typic. Stop that process (it may not accept a version-mismatched handshake), then try again.\n({message})"
        ),
        other => format!("Could not talk to the background service: {other}"),
    }
}

fn startup_failed(reason: &str) -> String {
    let mut message = format!("The background service could not start ({reason}).");
    let tail = log_tail(8);
    if !tail.is_empty() {
        message.push_str("\nThe end of its log:\n");
        message.push_str(&tail);
    }
    message.push_str(&format!("\n\nFull log: {}", log_path().display()));
    message
}

fn describe_status(status: ExitStatus) -> String {
    match status.code() {
        Some(code) => format!("exit code {code}"),
        None => "it was stopped by a signal".to_owned(),
    }
}

fn log_tail(lines: usize) -> String {
    let Ok(text) = fs::read_to_string(log_path()) else {
        return String::new();
    };
    let all: Vec<&str> = text.lines().collect();
    all[all.len().saturating_sub(lines)..]
        .iter()
        .map(|line| format!("  {line}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Starts `typic serve` detached from this terminal. Its output goes to the log file,
/// which is recreated each time so it only describes the current start.
fn start_background(socket: &Path) -> Result<Child, String> {
    let exe = env::current_exe().map_err(|e| format!("cannot find the typic program: {e}"))?;
    let log = log_path();
    if let Some(dir) = log.parent() {
        fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        // The log can contain provider errors and paths. It is for this user only.
        fs::set_permissions(dir, Permissions::from_mode(0o700))
            .map_err(|e| format!("cannot restrict {}: {e}", dir.display()))?;
    }
    let log_file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(0o600)
        .open(&log)
        .map_err(|e| format!("cannot open {}: {e}", log.display()))?;
    fs::set_permissions(&log, Permissions::from_mode(0o600))
        .map_err(|e| format!("cannot restrict {}: {e}", log.display()))?;

    let mut command = Command::new(exe);
    command
        .arg("serve")
        .arg("--socket")
        .arg(socket)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(log_file));
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // A separate process group keeps Ctrl+C in this terminal from stopping the service.
        command.process_group(0);
    }
    command
        .spawn()
        .map_err(|e| format!("could not start the background service: {e}"))
}

fn wait_until_stopped(socket: &Path) -> bool {
    let deadline = Instant::now() + SHUTDOWN_TIMEOUT;
    while UnixStream::connect(socket).is_ok() {
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(50));
    }
    true
}

/// Binds the listening socket. A live service is never displaced, a stale socket from an
/// earlier run is replaced, and anything else at that path is left alone.
fn bind(path: &Path) -> Result<UnixListener, String> {
    // The kernel limits socket paths to 107 bytes plus a terminator.
    const MAX_SOCKET_PATH: usize = 107;
    let length = path.as_os_str().len();
    if length > MAX_SOCKET_PATH {
        return Err(format!(
            "the socket path {} is too long ({length} characters; the limit is {MAX_SOCKET_PATH}). Set TYPIC_SOCKET to a shorter path.",
            path.display()
        ));
    }
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }

    // Serialize the inspect-remove-bind sequence. Without this, two starters that both see a
    // stale socket can remove each other's freshly bound live socket.
    let lock_path = path.with_file_name(".typic-bind.lock");
    let lock_file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .open(&lock_path)
        .map_err(|e| format!("cannot open {}: {e}", lock_path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        // SAFETY: `flock` only operates on the open file descriptor and blocks until the
        // other starter has finished its short critical section.
        if unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX) } != 0 {
            return Err(format!(
                "cannot lock {}: {}",
                lock_path.display(),
                std::io::Error::last_os_error()
            ));
        }
    }

    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_socket() => {
            if UnixStream::connect(path).is_ok() {
                return Err(format!(
                    "Typic is already running (listening on {}).",
                    path.display()
                ));
            }
            fs::remove_file(path)
                .map_err(|e| format!("cannot remove the old socket {}: {e}", path.display()))?;
        }
        Ok(_) => {
            return Err(format!(
                "{} exists and is not a socket; refusing to replace it",
                path.display()
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("cannot inspect {}: {error}", path.display())),
    }

    let listener = UnixListener::bind(path)
        .map_err(|e| format!("cannot listen on {}: {e}", path.display()))?;
    fs::set_permissions(path, Permissions::from_mode(0o600))
        .map_err(|e| format!("cannot restrict {}: {e}", path.display()))?;
    Ok(listener)
}
