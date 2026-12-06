//! `typic web`: the same chats, in a browser.
//!
//! The page is served by a small HTTP server on this computer, which turns each request into a call
//! to the service over its socket, and streams the service's events to the page as they happen.
//! The server listens on 127.0.0.1 only, and every API call must carry the token printed when it
//! starts, so other programs and other sites cannot use it.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use typic_protocol::client::ClientError;
use typic_protocol::framing::FrameError;
use typic_protocol::wire::{Request, ServerFrame};

use crate::daemon;

const PAGE: &str = include_str!("web/page.html");
/// Largest request body accepted.
const MAX_BODY: usize = 1024 * 1024;
/// Bounds on the request head, so a local client cannot make the page server buffer without
/// limit before it has even authenticated.
const MAX_HEAD_LINE: usize = 8 * 1024;
const MAX_HEADERS: usize = 100;
/// Browser connections this page server accepts at once. Each one owns a thread and, for a
/// stream, a service connection.
const MAX_CONNECTIONS: usize = 64;
/// How often an idle event stream writes a comment, which also reveals a closed browser.
const HEARTBEAT: Duration = Duration::from_secs(15);

#[derive(Debug)]
struct Incoming {
    method: String,
    path: String,
    query: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Incoming {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
}

/// Starts the server and prints where to open the page. Runs until interrupted.
pub fn serve(socket: &Path, port: u16) -> Result<(), String> {
    let token = new_token()?;
    // The page's "New chat" should work where `typic web` was started, not in the service's
    // default folder (which can be the home directory).
    let workspace = std::env::current_dir()
        .and_then(|path| path.canonicalize())
        .map_err(|e| format!("cannot find the folder you are in: {e}"))?;
    // Starts the service if it is not running, so the first page load does not fail.
    daemon::connect_or_start(socket)?;
    let listener = TcpListener::bind(("127.0.0.1", port))
        .map_err(|e| format!("cannot listen on port {port}: {e}"))?;
    let address = listener.local_addr().map_err(|e| e.to_string())?;
    println!("Typic is open in your browser at:\n  http://{address}/?token={token}");
    println!("Keep this window open. Press Ctrl+C to stop.");
    let token = Arc::new(token);
    let socket: Arc<PathBuf> = Arc::new(socket.to_path_buf());
    let workspace: Arc<PathBuf> = Arc::new(workspace);
    let active = Arc::new(AtomicUsize::new(0));
    for incoming in listener.incoming() {
        let stream = match incoming {
            Ok(stream) => stream,
            Err(error) => {
                eprintln!("typic: the web page could not accept a connection: {error}");
                thread::sleep(Duration::from_millis(100));
                continue;
            }
        };
        if active.load(Ordering::Acquire) >= MAX_CONNECTIONS {
            drop(stream);
            continue;
        }
        active.fetch_add(1, Ordering::AcqRel);
        let slot = WebSlot(Arc::clone(&active));
        let token = Arc::clone(&token);
        let socket = Arc::clone(&socket);
        let workspace = Arc::clone(&workspace);
        let spawned = thread::Builder::new()
            .name("typic-web".to_owned())
            .spawn(move || {
                let _slot = slot;
                let _ = handle(stream, &socket, &token, &workspace);
            });
        if let Err(error) = spawned {
            eprintln!("typic: the web page could not start a connection thread: {error}");
        }
    }
    Ok(())
}

/// Releases a web connection slot when its thread ends, even if it panics.
struct WebSlot(Arc<AtomicUsize>);

impl Drop for WebSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

fn new_token() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut bytes))
        .map_err(|e| format!("cannot make an access token: {e}"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

fn handle(
    mut stream: TcpStream,
    socket: &Path,
    token: &str,
    workspace: &Path,
) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    stream.set_write_timeout(Some(Duration::from_secs(30)))?;
    let request = match read_request(&stream) {
        Ok(request) => request,
        Err(_) => return respond(&mut stream, 400, "text/plain", b"bad request"),
    };
    if request.method == "GET" && request.path == "/" {
        if let Some(given) = query_param(&request.query, "token") {
            if given != token {
                return respond(&mut stream, 401, "text/plain", b"wrong access token");
            }
            return respond_redirect_with_cookie(&mut stream, token);
        }
        let cookie_token = request
            .header("cookie")
            .and_then(|cookies| cookie_value(cookies, "typic_token"));
        if cookie_token.as_deref() != Some(token) {
            return respond(
                &mut stream,
                401,
                "text/plain",
                b"Open the link printed by `typic web`, or run it again.",
            );
        }
        return respond(
            &mut stream,
            200,
            "text/html; charset=utf-8",
            PAGE.as_bytes(),
        );
    }
    if !request.path.starts_with("/api/") {
        return respond(&mut stream, 404, "text/plain", b"not found");
    }
    // API calls use the HttpOnly cookie set by the one-time bootstrap URL, or an explicit
    // header for scripts. Query tokens are never accepted here: they leak through history,
    // referrers and logs.
    let header_token = request.header("x-typic-token");
    let cookie_token = request
        .header("cookie")
        .and_then(|cookies| cookie_value(cookies, "typic_token"));
    if header_token.or(cookie_token.as_deref()) != Some(token) {
        return respond_json(
            &mut stream,
            401,
            &json!({"error": "the access token is missing or wrong"}),
        );
    }
    // The page server is local. A request addressed to another hostname can be a DNS-rebinding
    // attempt, even if it reaches 127.0.0.1.
    if let Some(host) = request.header("host") {
        let host = host.to_ascii_lowercase();
        let host = if let Some(rest) = host.strip_prefix('[') {
            rest.split(']').next().unwrap_or("")
        } else {
            host.split(':').next().unwrap_or("")
        };
        if !matches!(host, "localhost" | "127.0.0.1" | "::1") {
            return respond_json(
                &mut stream,
                400,
                &json!({"error": "this server only accepts requests addressed to localhost"}),
            );
        }
    }
    let segments: Vec<&str> = request.path["/api/".len()..]
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();
    match (request.method.as_str(), segments.as_slice()) {
        ("GET", ["sessions", id, "events"]) => stream_events(&mut stream, socket, id),
        _ => match api(&request, &segments, socket, workspace) {
            Ok(value) => respond_json(&mut stream, 200, &value),
            Err(message) => respond_json(&mut stream, 400, &json!({"error": message})),
        },
    }
}

/// Routes an API call to the service. Each call uses its own connection to the service.
fn api(
    request: &Incoming,
    segments: &[&str],
    socket: &Path,
    default_workspace: &Path,
) -> Result<Value, String> {
    let body = || -> Result<Value, String> {
        if request.body.is_empty() {
            return Ok(json!({}));
        }
        serde_json::from_slice(&request.body).map_err(|e| format!("the request is not JSON: {e}"))
    };
    let field = |value: &Value, name: &str| {
        value
            .get(name)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned()
    };
    match (request.method.as_str(), segments) {
        ("GET", ["status"]) => rpc(socket, json!({"method": "status"})),
        ("GET", ["sessions"]) => rpc(socket, json!({"method": "list_sessions"})),
        ("POST", ["sessions"]) => {
            let input = body()?;
            let workspace = field(&input, "workspace");
            let workspace = if workspace.trim().is_empty() {
                default_workspace.display().to_string()
            } else {
                workspace
            };
            rpc(
                socket,
                json!({"method": "create_session", "workspace": workspace}),
            )
        }
        ("GET", ["sessions", id, "history"]) => history(socket, id),
        ("POST", ["sessions", id, "messages"]) => {
            let input = body()?;
            rpc(
                socket,
                json!({
                    "method": "send_message",
                    "session_id": id,
                    "text": field(&input, "text"),
                    "attachments": input["attachments"].clone(),
                }),
            )
        }
        ("POST", ["sessions", id, "attachments"]) => upload_attachment(socket, id, &body()?),
        ("POST", ["sessions", id, "cancel"]) => {
            rpc(socket, json!({"method": "cancel", "session_id": id}))
        }
        ("POST", ["sessions", id, "permission"]) => {
            let input = body()?;
            rpc(
                socket,
                json!({
                    "method": "permission_reply",
                    "session_id": id,
                    "request_id": input["request_id"],
                    "allow": input["allow"].as_bool().unwrap_or(false),
                    "remember": input["remember"].as_bool().unwrap_or(false),
                }),
            )
        }
        ("POST", ["sessions", id, "undo"]) => {
            rpc(socket, json!({"method": "undo", "session_id": id}))
        }
        ("POST", ["sessions", id, "forget"]) => rpc(
            socket,
            json!({"method": "forget_approvals", "session_id": id}),
        ),
        ("POST", ["network"]) => {
            let input = body()?;
            let mode = field(&input, "mode");
            let result = rpc(socket, json!({"method": "set_network", "mode": mode}))?;
            // The service changes the live mode; the next service start reads the settings
            // file. A failure here must not hide the change that already took effect.
            if let Err(error) = crate::settings::set_network_at(&crate::settings::path(), &mode) {
                eprintln!("typic: the network mode changed but was not saved: {error}");
            }
            Ok(result)
        }
        ("GET", ["search"]) => {
            let query = query_param(&request.query, "q").unwrap_or_default();
            rpc(socket, json!({"method": "search_chats", "query": query}))
        }
        ("GET", ["model"]) => Ok(model_info(
            &query_param(&request.query, "provider").unwrap_or_default(),
            &query_param(&request.query, "model").unwrap_or_default(),
        )),
        _ => Err("there is no such request".to_owned()),
    }
}

/// What the catalogue on this computer knows about a chat's model: its display name, the
/// service's name, its context size and its price per million tokens. Unknown fields are null,
/// for a local model or a catalogue that has not been downloaded.
fn model_info(provider: &str, model: &str) -> Value {
    let online = crate::catalog::cached().map(|(providers, _)| providers);
    let found = online
        .as_ref()
        .and_then(|providers| providers.iter().find(|p| p.id == provider))
        .and_then(|p| p.models.iter().find(|m| m.id == model).map(|m| (p, m)));
    let provider_name = crate::catalog::name_of(provider).unwrap_or_else(|| provider.to_owned());
    match found {
        Some((_, m)) => json!({
            "name": m.name, "provider": provider_name, "context": m.context,
            "input_price": m.input_price, "output_price": m.output_price,
            "reasoning": m.reasoning, "images": m.images,
        }),
        None => json!({
            "name": model, "provider": provider_name, "context": null,
            "input_price": null, "output_price": null,
        }),
    }
}

/// Sends one request to the service and returns its result.
fn rpc(socket: &Path, request: Value) -> Result<Value, String> {
    let request: Request =
        serde_json::from_value(request).map_err(|e| format!("bad request: {e}"))?;
    let mut client = daemon::connect_or_start(socket)?;
    client
        .set_read_timeout(Some(Duration::from_secs(30)))
        .map_err(|e| format!("the service did not answer: {e}"))?;
    client.call(request).map_err(|e| e.to_string())
}

fn field(value: &Value, name: &str) -> String {
    value
        .get(name)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}

/// Stores a browser-uploaded image/PDF inside the chat's workspace and returns its path.
fn upload_attachment(socket: &Path, id: &str, input: &Value) -> Result<Value, String> {
    use base64::Engine;
    let session = rpc(socket, json!({"method": "get_session", "session_id": id}))?;
    let workspace = session["session"]["workspace"]
        .as_str()
        .ok_or("the chat has no workspace")?;
    let workspace = Path::new(workspace);
    let name = field(input, "name");
    let safe: String = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .collect();
    if safe.is_empty() || safe.starts_with('.') {
        return Err("the file needs a usable name".into());
    }
    let data = input["data"].as_str().ok_or("the upload has no data")?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .map_err(|_| "the upload is not valid base64")?;
    if bytes.len() > 8 * 1024 * 1024 {
        return Err("an attachment may be at most 8 MiB".into());
    }
    let directory = workspace.join(".typic/uploads");
    std::fs::create_dir_all(&directory).map_err(|e| format!("cannot store the upload: {e}"))?;
    let serial = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let file_name = format!("{serial}-{safe}");
    let path = directory.join(&file_name);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    use std::io::Write;
    let mut file = options
        .open(&path)
        .map_err(|e| format!("cannot store the upload: {e}"))?;
    file.write_all(&bytes)
        .map_err(|e| format!("cannot store the upload: {e}"))?;
    Ok(json!({"path": format!(".typic/uploads/{file_name}")}))
}

/// A chat's messages, all of them, across as many pages as it takes.
fn history(socket: &Path, id: &str) -> Result<Value, String> {
    let mut messages = Vec::new();
    let mut offset = 0;
    loop {
        let page = rpc(
            socket,
            json!({"method": "get_history", "session_id": id, "offset": offset}),
        )?;
        messages.extend(page["messages"].as_array().cloned().unwrap_or_default());
        match page.get("next_offset").and_then(Value::as_u64) {
            Some(next) => offset = next as usize,
            None => break,
        }
    }
    Ok(json!({"messages": messages}))
}

/// Holds one connection open for a chat and writes each of its events as a server-sent event.
fn stream_events(stream: &mut TcpStream, socket: &Path, id: &str) -> std::io::Result<()> {
    let mut client = match rpc_client(socket, json!({"method": "subscribe", "session_id": id})) {
        Ok(client) => client,
        Err(message) => {
            return respond_json(stream, 400, &json!({"error": message}));
        }
    };
    stream.write_all(
        b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n",
    )?;
    client
        .set_read_timeout(Some(HEARTBEAT))
        .map_err(|e| std::io::Error::other(format!("cannot time the event stream: {e}")))?;
    let mut last_write = Instant::now();
    loop {
        match client.next_frame() {
            Ok(Some(ServerFrame::Event {
                session_id, event, ..
            })) if session_id == id => {
                let data = serde_json::to_string(&event).unwrap_or_else(|_| "{}".to_owned());
                stream.write_all(format!("data: {data}\n\n").as_bytes())?;
                stream.flush()?;
                last_write = Instant::now();
            }
            Ok(Some(_)) => {}
            Ok(None) => return Ok(()),
            Err(error) if is_timeout(&error) => {
                // The service is idle. A comment keeps the browser connection alive and, more
                // importantly, a write failure here means the tab is gone, so this handler and
                // its service subscription can end.
                if last_write.elapsed() >= HEARTBEAT {
                    stream.write_all(b": keep-alive\n\n")?;
                    stream.flush()?;
                    last_write = Instant::now();
                }
            }
            Err(_) => return Ok(()),
        }
    }
}

fn is_timeout(error: &ClientError) -> bool {
    let io = match error {
        ClientError::Io(error) => Some(error),
        ClientError::Frame(FrameError::Io(error)) => Some(error),
        _ => None,
    };
    io.is_some_and(|error| {
        matches!(
            error.kind(),
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
        )
    })
}

/// A connection with one request already made on it, ready to read the frames that follow.
fn rpc_client(socket: &Path, request: Value) -> Result<typic_protocol::client::Client, String> {
    let request: Request =
        serde_json::from_value(request).map_err(|e| format!("bad request: {e}"))?;
    let mut client = daemon::connect_or_start(socket)?;
    client
        .set_read_timeout(Some(Duration::from_secs(30)))
        .map_err(|e| format!("the service did not answer: {e}"))?;
    client.call(request).map_err(|e| e.to_string())?;
    Ok(client)
}

/// Reads one line of the request head, refusing a line that would grow past the limit.
fn read_head_line<R: BufRead>(reader: &mut R, line: &mut String) -> std::io::Result<usize> {
    line.clear();
    let read = reader
        .by_ref()
        .take((MAX_HEAD_LINE + 1) as u64)
        .read_line(line)?;
    if line.len() > MAX_HEAD_LINE {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "a request line is too long",
        ));
    }
    Ok(read)
}

fn read_request(stream: &TcpStream) -> std::io::Result<Incoming> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    read_head_line(&mut reader, &mut line)?;
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or("").to_owned();
    let target = parts.next().unwrap_or("/");
    let (path, query) = match target.split_once('?') {
        Some((path, query)) => (path.to_owned(), query.to_owned()),
        None => (target.to_owned(), String::new()),
    };
    let mut headers = Vec::new();
    loop {
        if headers.len() >= MAX_HEADERS {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "too many headers",
            ));
        }
        let mut header = String::new();
        if read_head_line(&mut reader, &mut header)? == 0 {
            break;
        }
        let header = header.trim_end();
        if header.is_empty() {
            break;
        }
        if let Some((key, value)) = header.split_once(':') {
            headers.push((key.trim().to_ascii_lowercase(), value.trim().to_owned()));
        }
    }
    let length = headers
        .iter()
        .find(|(key, _)| key == "content-length")
        .and_then(|(_, value)| value.parse::<usize>().ok())
        .unwrap_or(0);
    if length > MAX_BODY {
        return Err(std::io::Error::other("the request is too large"));
    }
    let mut body = vec![0u8; length];
    reader.read_exact(&mut body)?;
    Ok(Incoming {
        method,
        path,
        query,
        headers,
        body,
    })
}

fn query_param(query: &str, name: &str) -> Option<String> {
    query.split('&').find_map(|pair| {
        let (key, value) = pair.split_once('=')?;
        (key == name).then(|| percent_decode(value))
    })
}

/// Undoes the escaping of a query value: `%20` and `+` become spaces, other `%XX` become their
/// character. Anything that is not a valid escape is kept as it is.
fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok();
                match hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                    Some(byte) => {
                        out.push(byte);
                        i += 2;
                    }
                    None => out.push(b'%'),
                }
            }
            other => out.push(other),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn respond_json(stream: &mut impl Write, status: u16, value: &Value) -> std::io::Result<()> {
    respond(
        stream,
        status,
        "application/json",
        value.to_string().as_bytes(),
    )
}

fn respond_redirect_with_cookie(stream: &mut impl Write, token: &str) -> std::io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 303 See Other\r\nLocation: /\r\nSet-Cookie: typic_token={token}; HttpOnly; SameSite=Strict; Path=/\r\nContent-Length: 0\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n"
    )?;
    stream.flush()
}

/// Reads one cookie value from a `Cookie` header.
fn cookie_value(header: &str, name: &str) -> Option<String> {
    header.split(';').find_map(|part| {
        let (key, value) = part.trim().split_once('=')?;
        (key == name).then(|| value.trim().to_owned())
    })
}

fn respond(stream: &mut impl Write, status: u16, kind: &str, body: &[u8]) -> std::io::Result<()> {
    let reason = match status {
        200 => "OK",
        303 => "See Other",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        _ => "Error",
    };
    write!(
        stream,
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nX-Frame-Options: DENY\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    stream.write_all(body)?;
    stream.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cookie_value_is_read_from_the_header() {
        assert_eq!(
            cookie_value("a=1; typic_token=abc; b=2", "typic_token").as_deref(),
            Some("abc")
        );
        assert_eq!(cookie_value("a=1", "typic_token"), None);
    }

    #[test]
    fn query_parameters_are_found_by_name() {
        assert_eq!(
            query_param("token=abc&x=1", "token").as_deref(),
            Some("abc")
        );
        assert_eq!(query_param("x=1", "token"), None);
        assert_eq!(
            query_param("q=round%20trip+here", "q").as_deref(),
            Some("round trip here")
        );
        assert_eq!(
            percent_decode("caf%C3%A9%2"),
            "café%2",
            "a broken escape is kept"
        );
    }

    #[test]
    fn a_request_is_read_with_its_headers_and_body() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let writer = thread::spawn(move || {
            let mut stream = TcpStream::connect(address).unwrap();
            stream
                .write_all(b"POST /api/sessions?x=1 HTTP/1.1\r\nHost: x\r\nX-Typic-Token: t\r\nContent-Length: 2\r\n\r\n{}")
                .unwrap();
        });
        let (server, _) = listener.accept().unwrap();
        let request = read_request(&server).unwrap();
        writer.join().unwrap();
        assert_eq!(request.method, "POST");
        assert_eq!(request.path, "/api/sessions");
        assert_eq!(request.query, "x=1");
        assert_eq!(request.header("x-typic-token"), Some("t"));
        assert_eq!(request.body, b"{}");
    }

    #[test]
    fn tokens_are_long_and_different_each_time() {
        let a = new_token().unwrap();
        let b = new_token().unwrap();
        assert_eq!(a.len(), 32);
        assert_ne!(a, b);
    }
}
