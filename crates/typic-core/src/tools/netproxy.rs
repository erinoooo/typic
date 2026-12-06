//! Trusted network access: a filtering proxy on the host, and a relay inside the sandbox that
//! carries a command's connections to it.
//!
//! A command in Trusted mode runs in its own network namespace, which has no route anywhere.
//! Its only way out is the loopback address inside the namespace, where the relay listens. The
//! relay forwards each connection over a Unix socket that is bound into the sandbox, and the
//! [`FilterProxy`] on the host accepts it. The proxy understands the two forms of proxied
//! request, `CONNECT host:port` and plain `http://` addresses. It opens a connection only to a
//! host on the allowed list, on a web port, and never to an address that is unspecified,
//! multicast, or link-local (where cloud metadata services live). Anything else is refused with
//! a short message, which the command and the model can read.

use std::ffi::{OsStr, OsString};
use std::io::{self, Read, Write};
use std::net::{IpAddr, Shutdown, TcpListener, TcpStream, ToSocketAddrs};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use super::sandbox::{INIT_FLAG, RELAY_ADDR, SANDBOX_SOCKET};

/// The hosts commands may reach in Trusted mode when the settings give no list: package
/// registries, code forges, and the documentation of common languages. An entry also covers
/// every subdomain of itself, so `github.com` covers `api.github.com` and `codeload.github.com`.
pub const TRUSTED_HOSTS: &[&str] = &[
    "pypi.org",
    "pythonhosted.org",
    "npmjs.org",
    "npmjs.com",
    "crates.io",
    "rubygems.org",
    "golang.org",
    "repo.maven.apache.org",
    "maven.org",
    "github.com",
    "githubusercontent.com",
    "debian.org",
    "ubuntu.com",
    "docs.python.org",
    "doc.rust-lang.org",
    "docs.rs",
];

/// Ports a command may reach through the proxy: plain web and secure web.
const WEB_PORTS: &[u16] = &[80, 443];
const MAX_HEAD_BYTES: usize = 16 * 1024;
const MAX_CONNECTIONS: usize = 64;
/// Decisions kept for one command. A command that makes a huge number of requests must not
/// grow the service's memory without bound.
const MAX_LOG_LINES: usize = 1000;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(50);

/// Which hosts and ports the proxy will open connections to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostFilter {
    hosts: Vec<String>,
    ports: Vec<u16>,
}

impl HostFilter {
    /// The filter for a list of hosts, on the web ports.
    pub fn new(hosts: &[String]) -> Self {
        Self::with_ports(hosts, WEB_PORTS)
    }

    pub fn with_ports(hosts: &[String], ports: &[u16]) -> Self {
        Self {
            hosts: hosts
                .iter()
                .filter_map(|entry| normalize_entry(entry))
                .collect(),
            ports: ports.to_vec(),
        }
    }

    /// Whether a connection to `host` on `port` is allowed. `host` should already be normalised.
    pub fn allows(&self, host: &str, port: u16) -> bool {
        self.ports.contains(&port) && self.hosts.iter().any(|entry| covers(entry, host))
    }

    /// Whether `host` itself is on the list, not merely covered by an entry above it. Only an
    /// exact entry may name a loopback address, so that a loopback service is reachable only
    /// when someone chose it by name.
    pub fn lists_exactly(&self, host: &str) -> bool {
        self.hosts.iter().any(|entry| entry == host)
    }
}

/// `https://Example.com./` becomes `example.com`; `*.example.com` becomes `example.com`.
fn normalize_entry(entry: &str) -> Option<String> {
    let entry = entry.trim().to_ascii_lowercase();
    let entry = entry
        .strip_prefix("https://")
        .or_else(|| entry.strip_prefix("http://"))
        .unwrap_or(&entry);
    let entry = entry.split(['/', ':']).next().unwrap_or("");
    let entry = entry.trim_start_matches("*.").trim_start_matches('.');
    let entry = entry.trim_end_matches('.');
    (!entry.is_empty()).then(|| entry.to_owned())
}

/// A host name as a request states it: lowercase, without a trailing dot or IPv6 brackets.
pub fn normalize_host(host: &str) -> String {
    host.trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

fn covers(entry: &str, host: &str) -> bool {
    host == entry || host.ends_with(&format!(".{entry}"))
}

static NEXT_DIR: AtomicUsize = AtomicUsize::new(0);

/// A running filter. Its socket lives in a private directory, which is removed when the value
/// is dropped; a command that outlives its call cannot reach the proxy afterwards.
pub struct FilterProxy {
    dir: PathBuf,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    log: Arc<Mutex<Vec<String>>>,
}

impl FilterProxy {
    pub fn start(filter: HostFilter) -> io::Result<Self> {
        let base = std::env::temp_dir();
        // Unix socket paths are short. A long temporary directory falls back to /tmp.
        let base = if base.as_os_str().len() > 60 {
            PathBuf::from("/tmp")
        } else {
            base
        };
        let dir = base.join(format!(
            "typic-net-{}-{}",
            std::process::id(),
            NEXT_DIR.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
        let listener = match UnixListener::bind(dir.join("proxy.sock")) {
            Ok(listener) => listener,
            Err(error) => {
                let _ = std::fs::remove_dir(&dir);
                return Err(error);
            }
        };
        listener.set_nonblocking(true)?;
        let stop = Arc::new(AtomicBool::new(false));
        let log = Arc::new(Mutex::new(Vec::new()));
        let thread = {
            let stop = Arc::clone(&stop);
            let log = Arc::clone(&log);
            let filter = Arc::new(filter);
            thread::spawn(move || accept_loop(listener, filter, stop, log))
        };
        Ok(Self {
            dir,
            stop,
            thread: Some(thread),
            log,
        })
    }

    /// What the proxy allowed and refused since it started, one line each, oldest first.
    pub fn take_log(&self) -> Vec<String> {
        let mut log = self.log.lock().unwrap_or_else(|p| p.into_inner());
        std::mem::take(&mut *log)
    }

    /// The directory holding the socket, to be bound into the sandbox.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The socket's path on the host.
    pub fn socket(&self) -> PathBuf {
        self.dir.join("proxy.sock")
    }
}

impl Drop for FilterProxy {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        let _ = std::fs::remove_file(self.socket());
        let _ = std::fs::remove_dir(&self.dir);
    }
}

fn accept_loop(
    listener: UnixListener,
    filter: Arc<HostFilter>,
    stop: Arc<AtomicBool>,
    log: Arc<Mutex<Vec<String>>>,
) {
    let open = Arc::new(AtomicUsize::new(0));
    while !stop.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, _)) => {
                if open.load(Ordering::SeqCst) >= MAX_CONNECTIONS {
                    // Too many at once: the connection is simply closed.
                    continue;
                }
                open.fetch_add(1, Ordering::SeqCst);
                let filter = Arc::clone(&filter);
                let open = Arc::clone(&open);
                let log = Arc::clone(&log);
                thread::spawn(move || {
                    let _ = stream.set_nonblocking(false);
                    handle(stream, &filter, &log);
                    open.fetch_sub(1, Ordering::SeqCst);
                });
            }
            Err(_) => thread::sleep(POLL),
        }
    }
}

/// Answers one proxy request, and carries the connection if it is allowed.
fn handle(mut client: UnixStream, filter: &HostFilter, log: &Mutex<Vec<String>>) {
    let note = |line: String| {
        let mut log = log.lock().unwrap_or_else(|p| p.into_inner());
        if log.len() < MAX_LOG_LINES {
            log.push(line);
        } else if log.len() == MAX_LOG_LINES {
            log.push("further network decisions were not recorded".to_owned());
        }
    };
    let Ok((head, rest)) = read_head(&mut client) else {
        return;
    };
    let first_line_end = find(&head, b"\r\n").unwrap_or(head.len());
    let first_line = String::from_utf8_lossy(&head[..first_line_end]).into_owned();
    let mut parts = first_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("");
    let version = parts.next().unwrap_or("HTTP/1.1");

    if method.eq_ignore_ascii_case("CONNECT") {
        let Some((host, port)) = split_authority(target, 443) else {
            return reply(
                &mut client,
                400,
                "CONNECT needs a host and port, such as example.com:443",
            );
        };
        match open(&host, port, filter) {
            Ok(mut upstream) => {
                note(format!("allowed {host}:{port}"));
                if client
                    .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                    .is_err()
                {
                    return;
                }
                if !rest.is_empty() && upstream.write_all(&rest).is_err() {
                    return;
                }
                bridge(client, upstream);
            }
            Err(refusal) => {
                note(format!("refused {host}:{port}"));
                reply(&mut client, refusal.status, &refusal.message);
            }
        }
        return;
    }

    if let Some(address) = target.strip_prefix("http://") {
        let (authority, path) = match address.find('/') {
            Some(index) => (&address[..index], &address[index..]),
            None => (address, "/"),
        };
        let Some((host, port)) = split_authority(authority, 80) else {
            return reply(&mut client, 400, "the address needs a host name");
        };
        match open(&host, port, filter) {
            Ok(mut upstream) => {
                note(format!("allowed {host}:{port}"));
                // Only the request line changes: the headers are forwarded as they came.
                let headers = &head[first_line_end.min(head.len())..];
                let mut out = format!("{method} {path} {version}").into_bytes();
                out.extend_from_slice(headers);
                if upstream.write_all(&out).is_err() {
                    return;
                }
                if !rest.is_empty() && upstream.write_all(&rest).is_err() {
                    return;
                }
                bridge(client, upstream);
            }
            Err(refusal) => {
                note(format!("refused {host}:{port}"));
                reply(&mut client, refusal.status, &refusal.message);
            }
        }
        return;
    }

    reply(
        &mut client,
        400,
        "typic's network proxy takes CONNECT requests and http:// addresses",
    );
}

/// Opens a connection to an allowed host, or says why it may not.
fn open(host: &str, port: u16, filter: &HostFilter) -> Result<TcpStream, Refusal> {
    let host = normalize_host(host);
    if !filter.allows(&host, port) {
        return Err(Refusal {
            status: 403,
            message: format!(
                "typic only lets commands reach trusted hosts on web ports, and {host}:{port} is not one of them.\n"
            ),
        });
    }
    let explicit = filter.lists_exactly(&host);
    let addresses = (host.as_str(), port)
        .to_socket_addrs()
        .map_err(|_| Refusal {
            status: 502,
            message: format!("could not find {host}\n"),
        })?;
    let mut last_error = None;
    let mut usable = 0;
    for address in addresses {
        if forbidden(address.ip(), explicit) {
            continue;
        }
        usable += 1;
        match TcpStream::connect_timeout(&address, CONNECT_TIMEOUT) {
            Ok(stream) => return Ok(stream),
            Err(error) => last_error = Some(error),
        }
    }
    Err(Refusal {
        status: 502,
        message: match (usable, last_error) {
            (0, _) => format!("{host} has no address that commands may use\n"),
            (_, Some(error)) => format!("could not connect to {host}:{port}: {error}\n"),
            _ => format!("could not connect to {host}:{port}\n"),
        },
    })
}

/// Addresses no proxied connection may use, even for an allowed name: the unspecified address,
/// multicast, and link-local addresses, which include cloud metadata services. Loopback is only
/// for a host named exactly on the list.
fn forbidden(address: IpAddr, explicit: bool) -> bool {
    match address {
        IpAddr::V4(v4) => forbidden_v4(v4, explicit),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return forbidden_v4(v4, explicit);
            }
            v6.is_unspecified()
                || v6.is_multicast()
                || (v6.segments()[0] & 0xfe00) == 0xfc00
                || (v6.segments()[0] & 0xffc0) == 0xfe80
                || (!explicit && (v6.is_loopback() || v6.is_unique_local()))
        }
    }
}

fn forbidden_v4(address: std::net::Ipv4Addr, explicit: bool) -> bool {
    let octets = address.octets();
    let cgnat = octets[0] == 100 && (64..=127).contains(&octets[1]);
    address.is_unspecified()
        || address.is_multicast()
        || address.is_link_local()
        || address.is_broadcast()
        || (!explicit && (address.is_private() || cgnat || address.is_loopback()))
}

struct Refusal {
    status: u16,
    message: String,
}

/// `host:port`, or `[v6]:port`, with `default_port` when no port is given.
fn split_authority(authority: &str, default_port: u16) -> Option<(String, u16)> {
    if let Some(rest) = authority.strip_prefix('[') {
        let (host, tail) = rest.split_once(']')?;
        let port = match tail.strip_prefix(':') {
            Some(port) => port.parse().ok()?,
            None => default_port,
        };
        return Some((host.to_owned(), port));
    }
    match authority.rsplit_once(':') {
        Some((host, port)) if !host.is_empty() => Some((host.to_owned(), port.parse().ok()?)),
        Some(_) => None,
        None if !authority.is_empty() => Some((authority.to_owned(), default_port)),
        None => None,
    }
}

fn reply(client: &mut UnixStream, status: u16, message: &str) {
    let reason = match status {
        400 => "Bad Request",
        403 => "Forbidden",
        _ => "Bad Gateway",
    };
    let _ = write!(
        client,
        "HTTP/1.1 {status} {reason}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{message}",
        message.len()
    );
}

/// Reads up to the end of the request head. Returns the head, and whatever followed it.
fn read_head(stream: &mut UnixStream) -> io::Result<(Vec<u8>, Vec<u8>)> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        if let Some(end) = find(&buffer, b"\r\n\r\n") {
            let rest = buffer.split_off(end + 4);
            return Ok((buffer, rest));
        }
        if buffer.len() > MAX_HEAD_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "request head too large",
            ));
        }
        let read = stream.read(&mut chunk)?;
        if read == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "no request"));
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// One end of a connection that can be split into a reader and a writer.
trait Duplex: Read + Write + Send + Sized + 'static {
    fn duplicate(&self) -> io::Result<Self>;
    /// Tells the other side nothing more will be sent.
    fn finish_writing(&self);
}

impl Duplex for UnixStream {
    fn duplicate(&self) -> io::Result<Self> {
        self.try_clone()
    }
    fn finish_writing(&self) {
        let _ = self.shutdown(Shutdown::Write);
    }
}

impl Duplex for TcpStream {
    fn duplicate(&self) -> io::Result<Self> {
        self.try_clone()
    }
    fn finish_writing(&self) {
        let _ = self.shutdown(Shutdown::Write);
    }
}

/// Copies both ways between two connections until both directions have finished.
fn bridge<A: Duplex, B: Duplex>(a: A, b: B) {
    let (Ok(mut a_reader), Ok(mut b_writer)) = (a.duplicate(), b.duplicate()) else {
        return;
    };
    let forward = thread::spawn(move || {
        let _ = io::copy(&mut a_reader, &mut b_writer);
        b_writer.finish_writing();
    });
    let mut b_reader = b;
    let mut a = a;
    let _ = io::copy(&mut b_reader, &mut a);
    a.finish_writing();
    let _ = forward.join();
}

/// Starts the relay: every connection to `listener` is carried to the socket at `socket`.
pub fn spawn_relay(listener: TcpListener, socket: PathBuf) -> JoinHandle<()> {
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let socket = socket.clone();
            thread::spawn(move || {
                if let Ok(upstream) = UnixStream::connect(&socket) {
                    bridge(stream, upstream);
                }
            });
        }
    })
}

/// Runs inside the sandbox when the program was started as its init: starts the relay on
/// [`RELAY_ADDR`], then runs the command that follows `--`, and returns its exit status.
/// Returns `None` when the program was started some other way, so normal start-up goes ahead.
///
/// The arguments are `typic --typic-sandbox-init <socket> -- <program> [arguments...]`.
pub fn init_from_args(args: &[OsString]) -> Option<i32> {
    if args.get(1).map(OsString::as_os_str) != Some(OsStr::new(INIT_FLAG)) {
        return None;
    }
    let socket = args
        .get(2)
        .map_or(SANDBOX_SOCKET, |s| s.to_str().unwrap_or(SANDBOX_SOCKET));
    let well_formed =
        args.get(3).map(OsString::as_os_str) == Some(OsStr::new("--")) && args.len() > 4;
    if !well_formed {
        eprintln!("typic: the sandbox init was started with the wrong arguments");
        return Some(2);
    }
    let listener = match TcpListener::bind(RELAY_ADDR) {
        Ok(listener) => listener,
        Err(error) => {
            eprintln!("typic: cannot start the sandbox relay on {RELAY_ADDR}: {error}");
            return Some(111);
        }
    };
    spawn_relay(listener, PathBuf::from(socket));
    match Command::new(&args[4]).args(&args[5..]).status() {
        Ok(status) => Some(
            status
                .code()
                .unwrap_or_else(|| status.signal().map_or(1, |signal| 128 + signal)),
        ),
        Err(error) => {
            eprintln!("typic: cannot run the command: {error}");
            Some(127)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader};

    use super::*;

    fn hosts(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn an_entry_covers_itself_and_its_subdomains_only() {
        let filter = HostFilter::new(&hosts(&["github.com"]));
        assert!(filter.allows("github.com", 443));
        assert!(filter.allows("api.github.com", 443));
        assert!(filter.allows("codeload.github.com", 80));
        assert!(
            !filter.allows("evilgithub.com", 443),
            "a suffix is not a subdomain"
        );
        assert!(!filter.allows("github.com.evil.example", 443));
        assert!(!filter.allows("example.com", 443));
    }

    #[test]
    fn only_web_ports_are_open_by_default() {
        let filter = HostFilter::new(&hosts(&["github.com"]));
        assert!(filter.allows("github.com", 80));
        assert!(filter.allows("github.com", 443));
        assert!(!filter.allows("github.com", 22), "ssh is not a web port");
        assert!(!filter.allows("github.com", 8080));
    }

    #[test]
    fn entries_are_normalised_and_hosts_are_compared_in_lowercase() {
        let filter = HostFilter::new(&hosts(&[
            "  HTTPS://PyPI.org/simple ",
            "*.crates.io",
            "npmjs.org.",
        ]));
        assert!(filter.allows(&normalize_host("PYPI.org."), 443));
        assert!(filter.allows("index.crates.io", 443));
        assert!(filter.allows("registry.npmjs.org", 443));
    }

    #[test]
    fn exact_entries_are_told_apart_from_covered_names() {
        let filter = HostFilter::new(&hosts(&["github.com"]));
        assert!(filter.lists_exactly("github.com"));
        assert!(!filter.lists_exactly("api.github.com"));
    }

    #[test]
    fn unspecified_multicast_and_link_local_addresses_are_never_used() {
        assert!(forbidden("0.0.0.0".parse().unwrap(), true));
        assert!(
            forbidden("169.254.169.254".parse().unwrap(), true),
            "cloud metadata"
        );
        assert!(forbidden("fe80::1".parse().unwrap(), true));
        assert!(forbidden("224.0.0.1".parse().unwrap(), true));
        assert!(forbidden("10.0.0.5".parse().unwrap(), false));
        assert!(forbidden("100.64.0.1".parse().unwrap(), false));
        assert!(forbidden("::ffff:169.254.169.254".parse().unwrap(), false));
        assert!(forbidden("fd00:ec2::254".parse().unwrap(), false));
        assert!(!forbidden("10.0.0.5".parse().unwrap(), true));
        assert!(!forbidden("140.82.112.3".parse().unwrap(), false));
    }

    #[test]
    fn loopback_is_only_used_for_a_host_named_exactly() {
        let loopback: IpAddr = "127.0.0.1".parse().unwrap();
        assert!(forbidden(loopback, false));
        assert!(!forbidden(loopback, true));
    }

    #[test]
    fn authorities_are_split_with_their_default_ports() {
        assert_eq!(
            split_authority("example.com", 443),
            Some(("example.com".into(), 443))
        );
        assert_eq!(
            split_authority("example.com:8443", 443),
            Some(("example.com".into(), 8443))
        );
        assert_eq!(split_authority("[::1]:443", 80), Some(("::1".into(), 443)));
        assert_eq!(split_authority(":443", 443), None);
        assert_eq!(split_authority("example.com:notaport", 443), None);
    }

    /// A plain TCP server that answers every connection with `text`, for the proxy to reach.
    fn server(text: &'static str) -> (u16, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let mut buffer = [0u8; 1024];
                let _ = stream.read(&mut buffer);
                let _ = stream.write_all(text.as_bytes());
            }
        });
        (port, handle)
    }

    /// Sends a raw request to the proxy's socket and returns everything it answers.
    fn ask(socket: &Path, request: &str) -> String {
        let mut stream = UnixStream::connect(socket).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        let mut answer = String::new();
        let _ = stream.read_to_string(&mut answer);
        answer
    }

    #[test]
    fn the_proxy_tunnels_to_an_allowed_host_and_refuses_the_rest() {
        let (port, _server) = server("pong");
        let filter = HostFilter::with_ports(&hosts(&["localhost"]), &[port, 443]);
        let proxy = FilterProxy::start(filter).unwrap();

        let mut stream = UnixStream::connect(proxy.socket()).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream
            .write_all(
                format!("CONNECT localhost:{port} HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes(),
            )
            .unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut status = String::new();
        reader.read_line(&mut status).unwrap();
        assert_eq!(status.trim(), "HTTP/1.1 200 Connection Established");
        // Skip the blank line that ends the proxy's answer, then read what the server sends.
        let mut blank = String::new();
        reader.read_line(&mut blank).unwrap();
        stream.write_all(b"ping").unwrap();
        let mut body = [0u8; 4];
        reader.read_exact(&mut body).unwrap();
        assert_eq!(&body, b"pong");

        let refused = ask(
            &proxy.socket(),
            "CONNECT evil.example:443 HTTP/1.1\r\nHost: evil.example\r\n\r\n",
        );
        assert!(refused.starts_with("HTTP/1.1 403 Forbidden"), "{refused}");
        assert!(
            refused.contains("evil.example:443"),
            "the reason names the host: {refused}"
        );

        let wrong_port = ask(
            &proxy.socket(),
            &format!(
                "CONNECT localhost:{} HTTP/1.1\r\nHost: localhost\r\n\r\n",
                port + 1
            ),
        );
        assert!(wrong_port.starts_with("HTTP/1.1 403"), "{wrong_port}");
    }

    #[test]
    fn plain_http_requests_are_forwarded_with_their_path() {
        let (port, _server) = server("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
        let filter = HostFilter::with_ports(&hosts(&["localhost"]), &[port]);
        let proxy = FilterProxy::start(filter).unwrap();
        let answer = ask(
            &proxy.socket(),
            &format!("GET http://localhost:{port}/index.html HTTP/1.1\r\nHost: localhost\r\n\r\n"),
        );
        assert!(answer.starts_with("HTTP/1.1 200 OK"), "{answer}");
        assert!(answer.ends_with("ok"), "{answer}");
    }

    #[test]
    fn a_request_that_is_not_a_proxy_request_is_refused() {
        let filter = HostFilter::new(&hosts(&["github.com"]));
        let proxy = FilterProxy::start(filter).unwrap();
        let answer = ask(
            &proxy.socket(),
            "GET /index.html HTTP/1.1\r\nHost: github.com\r\n\r\n",
        );
        assert!(answer.starts_with("HTTP/1.1 400"), "{answer}");
    }

    #[test]
    fn the_socket_disappears_when_the_proxy_is_dropped() {
        let proxy = FilterProxy::start(HostFilter::new(&hosts(&["github.com"]))).unwrap();
        let socket = proxy.socket();
        let dir = proxy.dir().to_path_buf();
        assert!(socket.exists());
        drop(proxy);
        assert!(!socket.exists());
        assert!(!dir.exists());
    }

    #[test]
    fn the_relay_carries_connections_to_the_proxy() {
        let (port, _server) = server("pong");
        let proxy =
            FilterProxy::start(HostFilter::with_ports(&hosts(&["localhost"]), &[port])).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let relay_port = listener.local_addr().unwrap().port();
        let _relay = spawn_relay(listener, proxy.socket());

        let mut stream = TcpStream::connect(("127.0.0.1", relay_port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream
            .write_all(
                format!("CONNECT localhost:{port} HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes(),
            )
            .unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut status = String::new();
        reader.read_line(&mut status).unwrap();
        assert!(status.starts_with("HTTP/1.1 200"), "{status}");
    }

    #[test]
    fn the_init_mode_is_only_taken_with_its_flag() {
        let plain: Vec<OsString> = vec!["typic".into(), "serve".into()];
        assert_eq!(init_from_args(&plain), None);
        let malformed: Vec<OsString> = vec!["typic".into(), INIT_FLAG.into()];
        assert_eq!(init_from_args(&malformed), Some(2));
    }

    #[test]
    fn every_decision_is_logged_for_the_command_that_made_it() {
        let filter = HostFilter::new(&hosts(&["github.com"]));
        let proxy = FilterProxy::start(filter).unwrap();
        let _ = ask(
            &proxy.socket(),
            "CONNECT evil.example:443 HTTP/1.1\r\nHost: evil.example\r\n\r\n",
        );
        assert_eq!(
            proxy.take_log(),
            vec!["refused evil.example:443".to_owned()]
        );
        assert!(proxy.take_log().is_empty(), "a log is handed over once");
    }
}
