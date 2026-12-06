//! The Unix-socket transport: accepts connections and runs the framing loop for each.
//!
//! Each connection has a reader (this module's `handle_connection`) and a writer thread.
//! Everything destined for a client goes through a bounded queue, so a slow client
//! cannot make the service buffer without limit or stall a turn.

use std::io::{self, BufReader, Write};
use std::net::TcpListener;
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::thread;
use std::time::Duration;

use typic_protocol::client::Transport;
use typic_protocol::codes;
use typic_protocol::framing::{self, FrameError};
use typic_protocol::wire::{ClientFrame, Request, ServerFrame};

use crate::service::{Connection, Service};

/// Frames a client may have queued before it is considered stalled.
pub const OUTBOX_CAPACITY: usize = 1024;
/// Bytes a client may have queued. A frame count alone permits a large multiple of this.
pub const OUTBOX_BYTES: usize = 8 * 1024 * 1024;
/// Longest a single socket write may block before the connection is abandoned.
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);

/// The sending side of one client. Frames are pre-serialised, newline-terminated strings,
/// shared between subscribers through `Arc` so fan-out does not copy them.
pub struct Outbox {
    queue: SyncSender<Arc<str>>,
    socket: Transport,
    bytes: Arc<AtomicUsize>,
}

impl Outbox {
    pub fn new(queue: SyncSender<Arc<str>>, socket: Transport, bytes: Arc<AtomicUsize>) -> Self {
        Self {
            queue,
            socket,
            bytes,
        }
    }

    /// Queues a line. Returns `false` and disconnects the client if the queue is full,
    /// its byte budget is exhausted, or the writer has gone.
    pub fn send(&self, line: Arc<str>) -> bool {
        let length = line.len();
        let previous = self.bytes.fetch_add(length, Ordering::AcqRel);
        if previous.saturating_add(length) > OUTBOX_BYTES {
            self.bytes.fetch_sub(length, Ordering::AcqRel);
            self.close();
            return false;
        }
        match self.queue.try_send(line) {
            Ok(()) => true,
            Err(_) => {
                self.bytes.fetch_sub(length, Ordering::AcqRel);
                self.close();
                false
            }
        }
    }

    pub fn close(&self) {
        let _ = self.socket.shutdown();
    }
}

/// Accepts connections until the listener fails. `max_connections` bounds the threads
/// (and therefore memory) the service can commit to clients.
pub fn serve(
    service: Arc<Service>,
    listener: UnixListener,
    max_connections: usize,
) -> io::Result<()> {
    let active = Arc::new(AtomicUsize::new(0));
    let socket_path = listener
        .local_addr()
        .ok()
        .and_then(|addr| addr.as_pathname().map(Path::to_path_buf));
    for incoming in listener.incoming() {
        let stream = match incoming {
            Ok(stream) => stream,
            Err(error) => {
                eprintln!("typic: accept failed: {error}");
                thread::sleep(Duration::from_millis(100));
                continue;
            }
        };
        if active.load(Ordering::Acquire) >= max_connections {
            eprintln!("typic: refusing a connection: {max_connections} are already open");
            continue;
        }

        active.fetch_add(1, Ordering::AcqRel);
        let slot = Slot(Arc::clone(&active));
        let service = Arc::clone(&service);
        let socket_path = socket_path.clone();
        let spawned = thread::Builder::new()
            .name("typic-conn".to_owned())
            .spawn(move || {
                let _slot = slot;
                handle_connection(&service, Transport::Unix(stream), socket_path.as_deref());
            });
        if let Err(error) = spawned {
            eprintln!("typic: cannot start a connection thread: {error}");
        }
    }
    Ok(())
}

/// Releases a connection slot when the connection thread ends, even if it panics.
struct Slot(Arc<AtomicUsize>);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Accepts authenticated TCP connections. The first line must be the bearer token; the
/// remaining bytes are the normal JSONL protocol.
pub fn serve_tcp(
    service: Arc<Service>,
    listener: TcpListener,
    token: String,
    max_connections: usize,
) -> io::Result<()> {
    let active = Arc::new(AtomicUsize::new(0));
    for incoming in listener.incoming() {
        let mut stream = match incoming {
            Ok(stream) => stream,
            Err(error) => {
                eprintln!("typic: TCP accept failed: {error}");
                thread::sleep(Duration::from_millis(100));
                continue;
            }
        };
        if active.load(Ordering::Acquire) >= max_connections {
            continue;
        }
        let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
        let _ = stream.set_write_timeout(Some(WRITE_TIMEOUT));
        let mut presented = String::new();
        let mut byte = [0u8; 1];
        while presented.len() <= 256 {
            match std::io::Read::read(&mut stream, &mut byte) {
                Ok(0) | Err(_) => break,
                Ok(_) if byte[0] == b'\n' => break,
                Ok(_) => presented.push(byte[0] as char),
            }
        }
        if presented.trim() != token {
            let _ = stream.write_all(
                b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
            continue;
        }
        let _ = stream.set_read_timeout(None);
        active.fetch_add(1, Ordering::AcqRel);
        let slot = Slot(Arc::clone(&active));
        let service = Arc::clone(&service);
        let spawned = thread::Builder::new()
            .name("typic-tcp-conn".to_owned())
            .spawn(move || {
                let _slot = slot;
                handle_connection(&service, Transport::Tcp(stream), None);
            });
        if let Err(error) = spawned {
            eprintln!("typic: cannot start a TCP connection thread: {error}");
        }
    }
    Ok(())
}

fn handle_connection(service: &Arc<Service>, stream: Transport, socket_path: Option<&Path>) {
    let (writer_stream, shutdown_stream) = match (stream.try_clone(), stream.try_clone()) {
        (Ok(writer), Ok(shutdown)) => (writer, shutdown),
        _ => {
            eprintln!("typic: cannot clone a client socket");
            return;
        }
    };
    // A client that has stopped reading must not hold its writer thread indefinitely.
    let _ = writer_stream.set_write_timeout(Some(WRITE_TIMEOUT));
    let (queue, lines) = mpsc::sync_channel::<Arc<str>>(OUTBOX_CAPACITY);
    let queued_bytes = Arc::new(AtomicUsize::new(0));
    let outbox = Arc::new(Outbox::new(
        queue,
        shutdown_stream,
        Arc::clone(&queued_bytes),
    ));
    let writer = match thread::Builder::new()
        .name("typic-write".to_owned())
        .spawn(move || write_loop(writer_stream, lines, queued_bytes))
    {
        Ok(handle) => handle,
        Err(_) => {
            outbox.close();
            return;
        }
    };

    let connection = Connection::new(service.next_connection_id(), Arc::clone(&outbox));
    let mut reader = BufReader::new(stream);
    let mut scratch = Vec::with_capacity(4096);
    let mut greeted = false;

    loop {
        let frame: ClientFrame = match framing::read_frame(&mut reader, &mut scratch) {
            Ok(Some(frame)) => frame,
            Ok(None) => break,
            Err(FrameError::Json(error)) => {
                let reply = ServerFrame::err(
                    0,
                    codes::INVALID_REQUEST,
                    format!("malformed frame: {error}"),
                );
                if !send_frame(&outbox, &reply) {
                    break;
                }
                continue;
            }
            Err(FrameError::TooLarge) => {
                let reply =
                    ServerFrame::err(0, codes::INVALID_REQUEST, "frame exceeds the size limit");
                send_frame(&outbox, &reply);
                break;
            }
            Err(FrameError::Io(_)) => break,
        };

        let is_hello = matches!(frame.request, Request::Hello { .. });
        if !greeted && !is_hello {
            let reply = ServerFrame::err(
                frame.id,
                codes::HANDSHAKE_REQUIRED,
                "the first request on a connection must be `hello`",
            );
            send_frame(&outbox, &reply);
            break;
        }

        let is_shutdown = matches!(&frame.request, Request::Shutdown);
        let reply = match service.dispatch(&connection, frame.request) {
            Ok(result) => ServerFrame::ok(frame.id, result),
            Err(error) => ServerFrame::err(frame.id, error.code, bounded(&error.message)),
        };
        let accepted = matches!(reply, ServerFrame::Response { error: None, .. });
        if is_hello && accepted {
            greeted = true;
        }
        if !send_frame(&outbox, &reply) {
            break;
        }
        if (is_hello && !accepted) || (is_shutdown && accepted) {
            // A shutdown reply is the last frame; leaving the read loop lets the writer drain
            // it and then reaches the process exit below. Waiting for the client to close the
            // connection would leave the service running after `typic stop`.
            break;
        }
    }

    // Graceful exit: stop sending events to this client, then let the writer drain whatever
    // is already queued (including a final reply) before the socket closes. Dropping the last
    // sender is what ends the writer loop, so the socket is not shut down here.
    service.disconnect(&connection);
    drop(connection);
    drop(outbox);
    let _ = writer.join();

    if service.shutdown_requested() {
        service.begin_shutdown();
        if let Some(path) = socket_path {
            let _ = std::fs::remove_file(path);
        }
        eprintln!("typic: the service was asked to stop; goodbye");
        std::process::exit(0);
    }
}

/// Error responses are frames too. A message that echoes a long user-supplied path or query
/// must not push the response over the protocol's frame limit.
fn bounded(message: &str) -> String {
    const MAX: usize = 2048;
    if message.chars().count() <= MAX {
        return message.to_owned();
    }
    let mut out: String = message.chars().take(MAX).collect();
    out.push('…');
    out
}

fn send_frame(outbox: &Outbox, frame: &ServerFrame) -> bool {
    let mut line = serde_json::to_string(frame).expect("frames always serialise");
    line.push('\n');
    outbox.send(Arc::from(line))
}

/// Writes queued lines until the queue closes or the socket fails, then closes the socket.
fn write_loop(mut socket: Transport, lines: Receiver<Arc<str>>, queued_bytes: Arc<AtomicUsize>) {
    for line in lines {
        let length = line.len();
        if socket.write_all(line.as_bytes()).is_err() {
            queued_bytes.fetch_sub(length, Ordering::AcqRel);
            break;
        }
        queued_bytes.fetch_sub(length, Ordering::AcqRel);
    }
    let _ = socket.shutdown();
}
