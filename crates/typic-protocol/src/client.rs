//! A small blocking client for the Unix-socket transport.
//!
//! Events can arrive at any time, so [`Client::call`] buffers any event frames it
//! sees while waiting for its response. The connection can also be split into a
//! reader and a writer so a UI can read events on one thread while sending on another.

use std::collections::VecDeque;
use std::io::{self, BufReader, Read, Write};
use std::net::TcpStream;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;

use crate::PROTOCOL_VERSION;
use crate::framing::{self, FrameError};
use crate::wire::{ClientFrame, HelloResult, Request, ServerFrame};

/// Events a blocking `call` may hold while waiting for its response. A subscribed client
/// should use the split reader instead of making calls indefinitely.
const MAX_BACKLOG: usize = 1024;

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("cannot connect to {}: {source}", path.display())]
    Connect { path: PathBuf, source: io::Error },
    #[error("connection closed by the service")]
    Closed,
    #[error("{code}: {message}")]
    Remote { code: String, message: String },
    #[error("protocol error: {0}")]
    Protocol(String),
    #[error(transparent)]
    Frame(#[from] FrameError),
    #[error("i/o error: {0}")]
    Io(#[from] io::Error),
}

/// The byte stream under a connection: a Unix socket locally, or TCP remotely.
#[derive(Debug)]
pub enum Transport {
    Unix(UnixStream),
    Tcp(TcpStream),
}

impl Read for Transport {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        match self {
            Transport::Unix(stream) => stream.read(buffer),
            Transport::Tcp(stream) => stream.read(buffer),
        }
    }
}

impl Write for Transport {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        match self {
            Transport::Unix(stream) => stream.write(buffer),
            Transport::Tcp(stream) => stream.write(buffer),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Transport::Unix(stream) => stream.flush(),
            Transport::Tcp(stream) => stream.flush(),
        }
    }
}

impl Transport {
    pub fn try_clone(&self) -> io::Result<Self> {
        match self {
            Transport::Unix(stream) => stream.try_clone().map(Transport::Unix),
            Transport::Tcp(stream) => stream.try_clone().map(Transport::Tcp),
        }
    }

    pub fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        match self {
            Transport::Unix(stream) => stream.set_read_timeout(timeout),
            Transport::Tcp(stream) => stream.set_read_timeout(timeout),
        }
    }

    pub fn set_write_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        match self {
            Transport::Unix(stream) => stream.set_write_timeout(timeout),
            Transport::Tcp(stream) => stream.set_write_timeout(timeout),
        }
    }

    pub fn shutdown(&self) -> io::Result<()> {
        match self {
            Transport::Unix(stream) => stream.shutdown(std::net::Shutdown::Both),
            Transport::Tcp(stream) => stream.shutdown(std::net::Shutdown::Both),
        }
    }
}

/// A connected, handshaken client.
pub struct Client {
    reader: FrameReader,
    writer: FrameWriter,
}

impl Client {
    /// Connects to the service socket and performs the `hello` handshake.
    pub fn connect(path: &Path, client_name: &str) -> Result<(Client, HelloResult), ClientError> {
        let stream = UnixStream::connect(path).map_err(|source| ClientError::Connect {
            path: path.to_path_buf(),
            source,
        })?;
        let stream = Transport::Unix(stream);
        let writer_stream = stream.try_clone()?;
        let mut client = Client {
            reader: FrameReader::new(stream),
            writer: FrameWriter::new(writer_stream),
        };
        let hello = client.call(Request::Hello {
            protocol_version: PROTOCOL_VERSION,
            client: client_name.to_owned(),
        })?;
        let hello: HelloResult = serde_json::from_value(hello)
            .map_err(|e| ClientError::Protocol(format!("malformed hello result: {e}")))?;
        if hello.protocol_version != PROTOCOL_VERSION {
            return Err(ClientError::Protocol(format!(
                "the service speaks protocol {}, but this client speaks {PROTOCOL_VERSION}",
                hello.protocol_version
            )));
        }
        Ok((client, hello))
    }

    /// Connects over TCP after sending the bearer token as the first line. The service must
    /// be listening with the same token; the rest of the connection is the normal protocol.
    pub fn connect_tcp(
        address: &str,
        token: &str,
        client_name: &str,
    ) -> Result<(Client, HelloResult), ClientError> {
        let stream = TcpStream::connect(address)?;
        let mut stream = Transport::Tcp(stream);
        stream.write_all(format!("{token}\n").as_bytes())?;
        stream.flush()?;
        let writer_stream = stream.try_clone()?;
        let mut client = Client {
            reader: FrameReader::new(stream),
            writer: FrameWriter::new(writer_stream),
        };
        let hello = client.call(Request::Hello {
            protocol_version: PROTOCOL_VERSION,
            client: client_name.to_owned(),
        })?;
        let hello: HelloResult = serde_json::from_value(hello)
            .map_err(|e| ClientError::Protocol(format!("malformed hello result: {e}")))?;
        if hello.protocol_version != PROTOCOL_VERSION {
            return Err(ClientError::Protocol(format!(
                "the service speaks protocol {}, but this client speaks {PROTOCOL_VERSION}",
                hello.protocol_version
            )));
        }
        Ok((client, hello))
    }

    /// Sends a request and waits for its response. Events received meanwhile are
    /// kept and returned by [`Client::next_frame`] later.
    pub fn call(&mut self, request: Request) -> Result<Value, ClientError> {
        let id = self.writer.send(request)?;
        loop {
            let frame = self.reader.read_wire()?.ok_or(ClientError::Closed)?;
            match frame {
                ServerFrame::Response {
                    id: response_id,
                    result,
                    error,
                } if response_id == id => {
                    return match error {
                        Some(err) => Err(ClientError::Remote {
                            code: err.code,
                            message: err.message,
                        }),
                        None => Ok(result.unwrap_or_else(|| Value::Object(Default::default()))),
                    };
                }
                other => {
                    if self.reader.backlog.len() >= MAX_BACKLOG {
                        return Err(ClientError::Protocol(
                            "too many events arrived while waiting for a response".into(),
                        ));
                    }
                    self.reader.backlog.push_back(other);
                }
            }
        }
    }

    /// Returns the next buffered or incoming frame, or `None` at end-of-stream.
    pub fn next_frame(&mut self) -> Result<Option<ServerFrame>, ClientError> {
        self.reader.next_frame()
    }

    /// Sets how long a read may wait before returning a timeout. The caller can use this to
    /// send heartbeats while a session is idle, or to avoid waiting forever on a stuck service.
    pub fn set_read_timeout(&self, timeout: Option<std::time::Duration>) -> io::Result<()> {
        self.reader.inner.get_ref().set_read_timeout(timeout)
    }

    /// Splits the connection so reading and writing can happen on different threads.
    pub fn split(self) -> (FrameReader, FrameWriter) {
        (self.reader, self.writer)
    }
}

/// The receiving half of a connection.
pub struct FrameReader {
    inner: BufReader<Transport>,
    scratch: Vec<u8>,
    backlog: VecDeque<ServerFrame>,
}

impl FrameReader {
    fn new(stream: Transport) -> Self {
        Self {
            inner: BufReader::new(stream),
            scratch: Vec::with_capacity(4096),
            backlog: VecDeque::new(),
        }
    }

    fn read_wire(&mut self) -> Result<Option<ServerFrame>, ClientError> {
        Ok(framing::read_frame(&mut self.inner, &mut self.scratch)?)
    }

    /// Returns the next buffered frame, or reads one from the socket.
    pub fn next_frame(&mut self) -> Result<Option<ServerFrame>, ClientError> {
        if let Some(frame) = self.backlog.pop_front() {
            return Ok(Some(frame));
        }
        self.read_wire()
    }
}

/// The sending half of a connection.
pub struct FrameWriter {
    inner: Transport,
    next_id: u64,
}

impl FrameWriter {
    fn new(stream: Transport) -> Self {
        Self {
            inner: stream,
            next_id: 1,
        }
    }

    /// Sends a request without waiting for its response and returns its id.
    pub fn send(&mut self, request: Request) -> Result<u64, ClientError> {
        let id = self.next_id;
        self.next_id += 1;
        framing::write_frame(&mut self.inner, &ClientFrame { id, request })?;
        Ok(id)
    }
}
