//! Model Context Protocol servers as tools.
//!
//! An MCP server is a program that speaks JSON-RPC over its standard input and output, one message
//! per line. Each configured server is started when Typic starts to learn its tools, and again for
//! every tool call, and stopped as soon as the answer is in. A server therefore runs only while it
//! is needed. Servers that keep state between calls are not supported yet, because every call
//! starts from nothing.
//!
//! Every server tool becomes a [`McpTool`] named `mcp__<server>__<tool>`. Running a server runs
//! someone else's program, so its tools need the `exec` permission.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::cancel::CancelToken;
use crate::permission::Capability;
use crate::tool::{Tool, ToolContext, ToolError, ToolOutput};

/// The protocol revision this client speaks.
pub const PROTOCOL_VERSION: &str = "2024-11-05";
/// Longest tool name a model API accepts.
const MAX_NAME: usize = 64;
/// A server is not allowed to grow the service's memory without limit.
const MAX_TOOL_TEXT_BYTES: usize = 1024 * 1024;
const MAX_LISTED_TOOLS: usize = 256;
/// One JSON-RPC line from a server. A broken or hostile server must not be able to allocate
/// unbounded memory before the request timeout.
const MAX_LINE_BYTES: usize = 4 * 1024 * 1024;
/// Notifications from a server are read on their own thread. A bounded queue gives a server
/// that talks faster than it answers backpressure instead of an ever-growing buffer.
const LINE_QUEUE: usize = 256;

/// How to start one server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerSpec {
    pub name: String,
    /// The program and its arguments, for a stdio server.
    pub command: Vec<String>,
    /// An HTTP endpoint, for a Streamable HTTP server.
    pub url: Option<String>,
    /// Extra HTTP headers, such as an authorization token.
    pub headers: std::collections::BTreeMap<String, String>,
    /// `legacy` (default, 2024-11-05) or `2026` for the stateless revision.
    pub protocol: Option<String>,
    pub timeout: Duration,
    /// Environment variables explicitly given to the server.
    pub env: std::collections::BTreeMap<String, String>,
    /// Names of variables inherited from the service, for a server that needs its own token.
    pub pass_env: Vec<String>,
}

/// A tool a server offers, as the server describes it.
#[derive(Debug, Clone, PartialEq)]
pub struct ServerTool {
    pub name: String,
    pub description: String,
    pub schema: Value,
}

/// One running server process, driven one request at a time.
struct Connection {
    child: Child,
    stdin: ChildStdin,
    lines: Receiver<String>,
    next_id: u64,
}

impl Connection {
    fn start(spec: &ServerSpec) -> Result<Self, String> {
        let modern = is_modern(spec);
        let (program, args) = spec
            .command
            .split_first()
            .ok_or_else(|| "the server has no command".to_owned())?;
        let mut command = Command::new(program);
        // MCP servers are configured programs, not trusted code. They do not inherit the
        // service's provider keys or other credentials unless the configuration names them.
        command
            .args(args)
            .env_clear()
            .env("PATH", "/usr/local/bin:/usr/bin:/bin")
            .env(
                "HOME",
                std::env::var_os("HOME").unwrap_or_else(|| "/tmp".into()),
            )
            .env("LANG", "C.UTF-8")
            .env("TERM", "xterm");
        for name in &spec.pass_env {
            if let Ok(value) = std::env::var(name) {
                command.env(name, value);
            }
        }
        command.envs(&spec.env);
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            // Make the server a process-group leader so a wrapper such as `npx` and the
            // program it starts can be killed together.
            command.process_group(0);
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("cannot start {program}: {e}"))?;
        let stdin = child.stdin.take().ok_or("no input to the server")?;
        let stdout = child.stdout.take().ok_or("no output from the server")?;
        let (tx, lines) = mpsc::sync_channel(LINE_QUEUE);
        thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut line = String::new();
            loop {
                line.clear();
                let read = reader
                    .by_ref()
                    .take((MAX_LINE_BYTES + 1) as u64)
                    .read_line(&mut line);
                match read {
                    Ok(0) | Err(_) => break,
                    Ok(_) if line.len() > MAX_LINE_BYTES => break,
                    Ok(_) => {
                        if tx.send(std::mem::take(&mut line)).is_err() {
                            break;
                        }
                    }
                }
            }
        });
        let mut connection = Self {
            child,
            stdin,
            lines,
            next_id: 0,
        };
        if modern {
            connection.request(
                "server/discover",
                json!({"_meta": modern_meta()}),
                spec.timeout,
                &CancelToken::new(),
            )?;
        } else {
            connection.request(
                "initialize",
                json!({
                    "protocolVersion": PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": {"name": "typic", "version": env!("CARGO_PKG_VERSION")},
                }),
                spec.timeout,
                &CancelToken::new(),
            )?;
            connection.notify("notifications/initialized")?;
        }
        Ok(connection)
    }

    fn send(&mut self, message: &Value) -> Result<(), String> {
        let mut line = message.to_string();
        line.push('\n');
        self.stdin
            .write_all(line.as_bytes())
            .and_then(|()| self.stdin.flush())
            .map_err(|e| format!("the server stopped listening: {e}"))
    }

    fn notify(&mut self, method: &str) -> Result<(), String> {
        self.send(&json!({"jsonrpc": "2.0", "method": method}))
    }

    /// Sends a request and waits for its answer, ignoring the server's own notifications.
    fn request(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
        cancel: &CancelToken,
    ) -> Result<Value, String> {
        self.next_id += 1;
        let id = self.next_id;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))?;
        let deadline = Instant::now() + timeout;
        loop {
            if cancel.is_cancelled() {
                return Err("cancelled".into());
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(format!("the server did not answer {method} in time"));
            }
            let line = match self
                .lines
                .recv_timeout((deadline - now).min(Duration::from_millis(50)))
            {
                Ok(line) => line,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => {
                    return Err("the server closed its output".into());
                }
            };
            let Ok(message) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if message["id"] != json!(id) {
                continue;
            }
            if let Some(error) = message.get("error") {
                let text = error["message"].as_str().unwrap_or("unknown error");
                return Err(format!("the server reported an error: {text}"));
            }
            return Ok(message["result"].clone());
        }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            // SAFETY: `killpg` only delivers a signal. The child was made a process-group
            // leader when it started; an already-empty group makes it return an error, which
            // is deliberately ignored.
            unsafe {
                libc::killpg(self.child.id() as libc::pid_t, libc::SIGKILL);
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A small JSON-RPC-over-HTTP client. Some servers keep a session id; it is sent on later calls.
struct HttpConnection {
    agent: ureq::Agent,
    url: String,
    headers: std::collections::BTreeMap<String, String>,
    session: Option<String>,
    next_id: u64,
}

impl HttpConnection {
    fn new(spec: &ServerSpec) -> Result<Self, String> {
        let url = spec
            .url
            .clone()
            .ok_or_else(|| "the server has no address".to_owned())?;
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(spec.timeout))
            .http_status_as_error(false)
            .build()
            .into();
        let mut connection = Self {
            agent,
            url,
            headers: spec.headers.clone(),
            session: None,
            next_id: 0,
        };
        if is_modern(spec) {
            connection.request("server/discover", json!({"_meta": modern_meta()}))?;
        } else {
            connection.request(
                "initialize",
                json!({
                    "protocolVersion": PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": {"name": "typic", "version": env!("CARGO_PKG_VERSION")},
                }),
            )?;
        }
        Ok(connection)
    }

    fn request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.next_id += 1;
        let id = self.next_id;
        let body = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let mut request = self
            .agent
            .post(&self.url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream");
        for (name, value) in &self.headers {
            request = request.header(name, value);
        }
        if let Some(session) = &self.session {
            request = request.header("Mcp-Session-Id", session);
        }
        let mut response = request
            .send(body.to_string())
            .map_err(|e| format!("cannot reach the MCP server: {e}"))?;
        if let Some(session) = response.headers().get("mcp-session-id") {
            if let Ok(session) = session.to_str() {
                self.session = Some(session.to_owned());
            }
        }
        let status = response.status().as_u16();
        let text = response
            .body_mut()
            .read_to_string()
            .map_err(|e| format!("the MCP server's answer could not be read: {e}"))?;
        let message: Value = serde_json::from_str(&text)
            .map_err(|_| format!("the MCP server returned HTTP {status} without JSON"))?;
        if let Some(error) = message.get("error") {
            return Err(format!(
                "the server reported an error: {}",
                error["message"].as_str().unwrap_or("unknown error")
            ));
        }
        Ok(message["result"].clone())
    }
}

fn http_tools(spec: &ServerSpec) -> Result<Vec<ServerTool>, String> {
    let mut connection = HttpConnection::new(spec)?;
    let result = connection.request("tools/list", json!({}))?;
    let tools = result["tools"].as_array().cloned().unwrap_or_default();
    Ok(tools
        .into_iter()
        .take(MAX_LISTED_TOOLS)
        .filter_map(|tool| {
            Some(ServerTool {
                name: tool["name"].as_str()?.to_owned(),
                description: tool["description"].as_str().unwrap_or("").to_owned(),
                schema: tool
                    .get("inputSchema")
                    .cloned()
                    .unwrap_or_else(|| json!({"type": "object"})),
            })
        })
        .collect())
}

fn http_call(spec: &ServerSpec, tool: &str, arguments: &Value) -> Result<(String, bool), String> {
    let mut connection = HttpConnection::new(spec)?;
    let result = connection.request("tools/call", json!({"name": tool, "arguments": arguments}))?;
    Ok(parse_call_result(&result))
}

/// A long-lived MCP server. Stdio servers start lazily, keep their state, and are stopped
/// after five idle minutes. HTTP servers are stateless and only keep their configuration.
pub struct McpServer {
    spec: ServerSpec,
    connection: Mutex<Option<(Connection, Instant)>>,
}

impl McpServer {
    pub fn new(spec: ServerSpec) -> Self {
        Self {
            spec,
            connection: Mutex::new(None),
        }
    }

    /// Starts the server now and returns it with its tools.
    pub fn connect(spec: ServerSpec) -> Result<(Arc<Self>, Vec<ServerTool>), String> {
        let server = Arc::new(Self::new(spec));
        let tools = server.list_tools()?;
        Ok((server, tools))
    }

    pub fn list_tools(&self) -> Result<Vec<ServerTool>, String> {
        if self.spec.url.is_some() {
            return http_tools(&self.spec);
        }
        let result = self.with_connection(|connection| {
            connection.request(
                "tools/list",
                if is_modern(&self.spec) {
                    json!({"_meta": modern_meta()})
                } else {
                    json!({})
                },
                self.spec.timeout,
                &CancelToken::new(),
            )
        })?;
        Ok(parse_tools(&result))
    }

    pub fn call_tool(
        &self,
        tool: &str,
        arguments: &Value,
        cancel: &CancelToken,
    ) -> Result<(String, bool), String> {
        if self.spec.url.is_some() {
            return http_call(&self.spec, tool, arguments);
        }
        let result = self.with_connection(|connection| {
            connection.request(
                "tools/call",
                if is_modern(&self.spec) {
                    json!({"name": tool, "arguments": arguments, "_meta": modern_meta()})
                } else {
                    json!({"name": tool, "arguments": arguments})
                },
                self.spec.timeout,
                cancel,
            )
        })?;
        Ok(parse_call_result(&result))
    }

    fn with_connection<T>(
        &self,
        run: impl FnOnce(&mut Connection) -> Result<T, String>,
    ) -> Result<T, String> {
        let mut guard = self
            .connection
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if guard
            .as_ref()
            .is_some_and(|(_, last)| last.elapsed() > Duration::from_secs(300))
        {
            *guard = None;
        }
        if guard.is_none() {
            *guard = Some((Connection::start(&self.spec)?, Instant::now()));
        }
        let (connection, last) = guard.as_mut().expect("connection was just created");
        *last = Instant::now();
        match run(connection) {
            Ok(value) => Ok(value),
            Err(error) => {
                // A broken pipe or crash means the next call should start a fresh server.
                *guard = None;
                Err(error)
            }
        }
    }
}

fn parse_tools(result: &Value) -> Vec<ServerTool> {
    let tools = result["tools"].as_array().cloned().unwrap_or_default();
    tools
        .into_iter()
        .take(MAX_LISTED_TOOLS)
        .filter_map(|tool| {
            Some(ServerTool {
                name: tool["name"].as_str()?.to_owned(),
                description: tool["description"].as_str().unwrap_or("").to_owned(),
                schema: tool
                    .get("inputSchema")
                    .cloned()
                    .unwrap_or_else(|| json!({"type": "object"})),
            })
        })
        .collect()
}

fn is_modern(spec: &ServerSpec) -> bool {
    spec.protocol
        .as_deref()
        .is_some_and(|version| version.starts_with("2026"))
}

fn modern_meta() -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientInfo": {
            "name": "typic",
            "version": env!("CARGO_PKG_VERSION")
        },
        "io.modelcontextprotocol/clientCapabilities": {}
    })
}

/// Starts a server, asks for its tools, and stops it. Useful for one-shot discovery/tests.
pub fn list_tools(spec: &ServerSpec) -> Result<Vec<ServerTool>, String> {
    McpServer::new(spec.clone()).list_tools()
}

/// Calls one server tool. Useful for tests; the service reuses [`McpServer`].
pub fn call_tool(
    spec: &ServerSpec,
    tool: &str,
    arguments: &Value,
    cancel: &CancelToken,
) -> Result<(String, bool), String> {
    McpServer::new(spec.clone()).call_tool(tool, arguments, cancel)
}

fn parse_call_result(result: &Value) -> (String, bool) {
    let mut text = String::new();
    let mut truncated = false;
    for item in result["content"].as_array().cloned().unwrap_or_default() {
        let piece = if item["type"] == "text" {
            item["text"].as_str().unwrap_or("").to_owned()
        } else {
            format!("[{} content]", item["type"].as_str().unwrap_or("other"))
        };
        if text.len() + piece.len() + 1 > MAX_TOOL_TEXT_BYTES {
            let room = MAX_TOOL_TEXT_BYTES.saturating_sub(text.len());
            let mut cut = room.min(piece.len());
            while cut > 0 && !piece.is_char_boundary(cut) {
                cut -= 1;
            }
            text.push_str(&piece[..cut]);
            truncated = true;
            break;
        }
        text.push_str(&piece);
        text.push('\n');
    }
    if truncated {
        text.push_str("\n[output truncated]");
    }
    (
        text.trim_end().to_owned(),
        result["isError"].as_bool().unwrap_or(false),
    )
}

/// A server's tool, offered to the model like any built-in one.
pub struct McpTool {
    server: Arc<McpServer>,
    tool: ServerTool,
    name: String,
}

impl McpTool {
    pub fn new(server: ServerSpec, tool: ServerTool) -> Self {
        let name = tool_name(&server.name, &tool.name);
        Self {
            server: Arc::new(McpServer::new(server)),
            tool,
            name,
        }
    }

    pub fn from_server(server: Arc<McpServer>, tool: ServerTool) -> Self {
        let name = tool_name(&server.spec.name, &tool.name);
        Self { server, tool, name }
    }
}

/// `mcp__<server>__<tool>`, with characters a model API would reject replaced and the length capped.
pub fn tool_name(server: &str, tool: &str) -> String {
    let clean = |text: &str| -> String {
        text.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect()
    };
    let name = format!("mcp__{}__{}", clean(server), clean(tool));
    if name.len() <= MAX_NAME {
        return name;
    }
    // Truncating alone would make two long names collide, and the registry would panic when
    // the second one is registered. A short hash keeps them distinct and the result stable.
    let mut hasher = DefaultHasher::new();
    name.hash(&mut hasher);
    let hash = format!("{:08x}", hasher.finish() as u32);
    let keep = MAX_NAME - hash.len() - 1;
    format!("{}_{hash}", &name[..keep])
}

impl Tool for McpTool {
    fn name(&self) -> &str {
        &self.name
    }

    fn description(&self) -> &str {
        &self.tool.description
    }

    fn parameters(&self) -> Value {
        self.tool.schema.clone()
    }

    fn capability(&self) -> Capability {
        Capability::Exec
    }

    fn describe(&self, arguments: &Value) -> String {
        format!(
            "run the {} tool of the {} server with {}",
            self.tool.name,
            self.server.spec.name,
            crate::tool::truncate_chars(&arguments.to_string(), 4096)
        )
    }

    fn invoke(&self, ctx: &ToolContext<'_>, arguments: &Value) -> Result<ToolOutput, ToolError> {
        let (content, is_error) = self
            .server
            .call_tool(&self.tool.name, arguments, ctx.cancel)
            .map_err(ToolError::Failed)?;
        Ok(ToolOutput { content, is_error })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::TempDir;

    /// A minimal server: it answers initialize, tools/list and tools/call on stdin and stdout.
    const FAKE_SERVER: &str = r#"
import json, sys
for line in sys.stdin:
    msg = json.loads(line)
    if "id" not in msg:
        continue
    method = msg["method"]
    if method == "initialize":
        result = {"protocolVersion": "2024-11-05", "capabilities": {}, "serverInfo": {"name": "fake"}}
    elif method == "tools/list":
        result = {"tools": [{"name": "echo", "description": "echo the text", "inputSchema": {"type": "object"}}]}
    elif method == "tools/call":
        text = msg["params"]["arguments"].get("text", "")
        result = {"content": [{"type": "text", "text": "echo: " + text}], "isError": text == "fail"}
    else:
        result = {}
    print(json.dumps({"jsonrpc": "2.0", "id": msg["id"], "result": result}), flush=True)
"#;

    fn python() -> Option<&'static str> {
        ["python3", "python"].into_iter().find(|p| {
            Command::new(p)
                .arg("--version")
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false)
        })
    }

    fn fake_spec(folder: &std::path::Path) -> Option<ServerSpec> {
        let script = folder.join("server.py");
        std::fs::write(&script, FAKE_SERVER).unwrap();
        Some(ServerSpec {
            name: "fake".into(),
            command: vec![python()?.into(), script.display().to_string()],
            url: None,
            headers: Default::default(),
            protocol: None,
            timeout: Duration::from_secs(10),
            env: Default::default(),
            pass_env: Vec::new(),
        })
    }

    #[test]
    fn tool_names_are_namespaced_and_api_safe() {
        assert_eq!(
            tool_name("my server", "read.file"),
            "mcp__my_server__read_file"
        );
        let long_a = tool_name("s", &"x".repeat(200));
        let long_b = tool_name("s", &"y".repeat(200));
        assert!(long_a.len() <= MAX_NAME);
        assert!(long_b.len() <= MAX_NAME);
        assert_ne!(long_a, long_b, "long names must not collapse to one name");
    }

    #[test]
    fn a_server_is_asked_for_its_tools_and_can_be_called() {
        let dir = TempDir::new();
        let Some(spec) = fake_spec(dir.path()) else {
            return;
        };
        let tools = list_tools(&spec).unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "echo");

        let cancel = CancelToken::new();
        let (text, failed) = call_tool(&spec, "echo", &json!({"text": "hi"}), &cancel).unwrap();
        assert_eq!(text, "echo: hi");
        assert!(!failed);
        let (_, failed) = call_tool(&spec, "echo", &json!({"text": "fail"}), &cancel).unwrap();
        assert!(failed, "the server's own failure is reported as one");
    }

    #[test]
    fn a_2026_server_uses_discover_without_initialize() {
        let dir = TempDir::new();
        let Some(mut spec) = fake_spec(dir.path()) else {
            return;
        };
        spec.protocol = Some("2026".into());
        let tools = list_tools(&spec).unwrap();
        assert_eq!(tools.len(), 1);
        let cancel = CancelToken::new();
        let (text, failed) = call_tool(&spec, "echo", &json!({"text": "modern"}), &cancel).unwrap();
        assert_eq!(text, "echo: modern");
        assert!(!failed);
    }

    #[test]
    fn a_tool_wrapper_runs_the_server_through_the_tool_interface() {
        let dir = TempDir::new();
        let Some(spec) = fake_spec(dir.path()) else {
            return;
        };
        let tool = McpTool::new(
            spec,
            ServerTool {
                name: "echo".into(),
                description: "echo".into(),
                schema: json!({"type": "object"}),
            },
        );
        assert_eq!(tool.name(), "mcp__fake__echo");
        assert_eq!(tool.capability(), Capability::Exec);
        let cancel = CancelToken::new();
        let ctx = ToolContext {
            workspace: dir.path(),
            cancel: &cancel,
            undo: None,
            hidden: &[],
        };
        let output = tool.invoke(&ctx, &json!({"text": "yo"})).unwrap();
        assert_eq!(output.content, "echo: yo");
    }

    #[test]
    fn a_server_that_cannot_start_is_reported_not_hidden() {
        let spec = ServerSpec {
            name: "missing".into(),
            command: vec!["/definitely/not/a/program".into()],
            url: None,
            headers: Default::default(),
            protocol: None,
            timeout: Duration::from_secs(1),
            env: Default::default(),
            pass_env: Vec::new(),
        };
        assert!(list_tools(&spec).unwrap_err().contains("cannot start"));
    }
}
