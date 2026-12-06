//! Minimal Language Server Protocol client for diagnostics.
//!
//! A server is started for one diagnostics request, initialized, sent `didOpen`, and stopped
//! after the answer. This keeps idle overhead at zero and avoids a resident process per
//! project. Servers are opt-in through `[lsp.<name>]` or auto-detected on `PATH`.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value, json};

const MAX_MESSAGE: usize = 4 * 1024 * 1024;
const DIAGNOSTIC_TIMEOUT: Duration = Duration::from_secs(8);

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct LspServerConfig {
    pub command: Vec<String>,
    #[serde(default)]
    pub extensions: Vec<String>,
}

pub struct LspManager {
    servers: BTreeMap<String, LspServerConfig>,
}

impl LspManager {
    pub fn new(servers: BTreeMap<String, LspServerConfig>) -> Self {
        Self { servers }
    }

    /// Returns diagnostics for one file. `None` means no configured or detectable server
    /// understands this extension.
    pub fn diagnostics(&self, workspace: &Path, path: &Path) -> Result<Option<String>, String> {
        let extension = path
            .extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or_default();
        let selected = self
            .servers
            .iter()
            .find(|(_, config)| config.extensions.iter().any(|ext| ext == extension))
            .map(|(name, config)| (name.clone(), config.clone()))
            .or_else(|| detect(extension).map(|(name, config)| (name.to_owned(), config)));
        let Some((name, config)) = selected else {
            return Ok(None);
        };
        let Some((program, args)) = config.command.split_first() else {
            return Err(format!("the `{name}` language server has no command"));
        };
        let text = std::fs::read_to_string(path)
            .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
        let args: Vec<String> = args.to_vec();
        let mut client = LspClient::start(program, &args, workspace)?;
        let result = client.diagnostics(path, extension, &text);
        client.stop();
        result.map(Some)
    }
}

fn detect(extension: &str) -> Option<(&'static str, LspServerConfig)> {
    let (name, command, extensions): (&str, &[&str], &[&str]) = match extension {
        "rs" => ("rust", &["rust-analyzer"], &["rs"]),
        "py" => ("python", &["pyright-langserver", "--stdio"], &["py"]),
        "ts" | "tsx" | "js" | "jsx" => (
            "typescript",
            &["typescript-language-server", "--stdio"],
            &["ts", "tsx", "js", "jsx"],
        ),
        "go" => ("go", &["gopls"], &["go"]),
        _ => return None,
    };
    if !on_path(command[0]) {
        return None;
    }
    Some((
        name,
        LspServerConfig {
            command: command.iter().map(|arg| (*arg).to_owned()).collect(),
            extensions: extensions.iter().map(|ext| (*ext).to_owned()).collect(),
        },
    ))
}

fn on_path(program: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|paths| {
        std::env::split_paths(&paths).any(|directory| directory.join(program).is_file())
    })
}

struct LspClient {
    child: Child,
    input: std::process::ChildStdin,
    output: BufReader<std::process::ChildStdout>,
    next_id: u64,
}

impl LspClient {
    fn start(program: &str, args: &[String], workspace: &Path) -> Result<Self, String> {
        let mut child = Command::new(program)
            .args(args)
            .current_dir(workspace)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| format!("cannot start {program}: {error}"))?;
        let input = child
            .stdin
            .take()
            .ok_or("the language server has no input")?;
        let output = BufReader::new(
            child
                .stdout
                .take()
                .ok_or("the language server has no output")?,
        );
        let mut client = Self {
            child,
            input,
            output,
            next_id: 1,
        };
        client.request(
            "initialize",
            json!({
                "processId": std::process::id(),
                "rootUri": file_uri(workspace),
                "capabilities": {},
                "workspaceFolders": [{"uri": file_uri(workspace), "name": "workspace"}]
            }),
            DIAGNOSTIC_TIMEOUT,
        )?;
        client.notify("initialized", json!({}))?;
        Ok(client)
    }

    fn send(&mut self, value: &Value) -> Result<(), String> {
        let body = serde_json::to_vec(value).map_err(|error| error.to_string())?;
        write!(self.input, "Content-Length: {}\r\n\r\n", body.len())
            .and_then(|()| self.input.write_all(&body))
            .and_then(|()| self.input.flush())
            .map_err(|error| format!("the language server stopped listening: {error}"))
    }

    fn notify(&mut self, method: &str, params: Value) -> Result<(), String> {
        self.send(&json!({"jsonrpc": "2.0", "method": method, "params": params}))
    }

    fn request(&mut self, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))?;
        let deadline = Instant::now() + timeout;
        loop {
            if Instant::now() >= deadline {
                return Err(format!(
                    "the language server did not answer {method} in time"
                ));
            }
            let Some(message) = self.read_message(deadline)? else {
                return Err("the language server closed its output".into());
            };
            if message.get("id").and_then(Value::as_u64) == Some(id) {
                if let Some(error) = message.get("error") {
                    return Err(format!(
                        "the language server reported an error: {}",
                        error["message"].as_str().unwrap_or("unknown")
                    ));
                }
                return Ok(message.get("result").cloned().unwrap_or(Value::Null));
            }
        }
    }

    fn diagnostics(&mut self, path: &Path, extension: &str, text: &str) -> Result<String, String> {
        let uri = file_uri(path);
        let language = match extension {
            "rs" => "rust",
            "py" => "python",
            "ts" => "typescript",
            "tsx" => "typescriptreact",
            "js" => "javascript",
            "jsx" => "javascriptreact",
            "go" => "go",
            other => other,
        };
        self.notify(
            "textDocument/didOpen",
            json!({
                "textDocument": {
                    "uri": uri,
                    "languageId": language,
                    "version": 1,
                    "text": text
                }
            }),
        )?;
        let deadline = Instant::now() + DIAGNOSTIC_TIMEOUT;
        let mut diagnostics = None;
        while Instant::now() < deadline {
            let Some(message) = self.read_message(deadline)? else {
                break;
            };
            if message.get("method").and_then(Value::as_str)
                == Some("textDocument/publishDiagnostics")
                && message["params"]["uri"].as_str() == Some(uri.as_str())
            {
                diagnostics = Some(message["params"]["diagnostics"].clone());
                break;
            }
        }
        let _ = self.notify(
            "textDocument/didClose",
            json!({"textDocument": {"uri": uri}}),
        );
        let Some(diagnostics) = diagnostics else {
            return Ok("No diagnostics were reported.".to_owned());
        };
        let items = diagnostics.as_array().cloned().unwrap_or_default();
        if items.is_empty() {
            return Ok("No diagnostics.".to_owned());
        }
        let mut out = String::new();
        for item in items {
            let severity = match item["severity"].as_u64().unwrap_or(1) {
                1 => "error",
                2 => "warning",
                3 => "info",
                _ => "hint",
            };
            let line = item["range"]["start"]["line"].as_u64().unwrap_or(0) + 1;
            let column = item["range"]["start"]["character"].as_u64().unwrap_or(0) + 1;
            out.push_str(&format!(
                "{}:{line}:{column}: {severity}: {}\n",
                path.display(),
                item["message"].as_str().unwrap_or("")
            ));
        }
        Ok(out)
    }

    fn read_message(&mut self, deadline: Instant) -> Result<Option<Value>, String> {
        let mut length = None;
        loop {
            if Instant::now() >= deadline {
                return Err("the language server did not answer in time".into());
            }
            let mut line = String::new();
            if self
                .output
                .read_line(&mut line)
                .map_err(|error| error.to_string())?
                == 0
            {
                return Ok(None);
            }
            let line = line.trim_end();
            if line.is_empty() {
                break;
            }
            if let Some(value) = line.strip_prefix("Content-Length:") {
                length = value.trim().parse::<usize>().ok();
            }
        }
        let Some(length) = length else {
            return Err("the language server sent no Content-Length".into());
        };
        if length > MAX_MESSAGE {
            return Err("the language server sent an oversized message".into());
        }
        let mut body = vec![0u8; length];
        self.output
            .read_exact(&mut body)
            .map_err(|error| error.to_string())?;
        serde_json::from_slice(&body)
            .map(Some)
            .map_err(|error| format!("the language server sent invalid JSON: {error}"))
    }

    fn stop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for LspClient {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn file_uri(path: &Path) -> String {
    let mut out = String::from("file://");
    for byte in path.to_string_lossy().bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'.' | b'-' | b'_' | b'~' => {
                out.push(byte as char)
            }
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const FAKE: &str = r#"
import sys, json
def read():
    headers = {}
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        if line in (b"\r\n", b"\n"):
            break
        key, value = line.decode().split(":", 1)
        headers[key.lower()] = value.strip()
    return json.loads(sys.stdin.buffer.read(int(headers["content-length"])))
def send(value):
    body = json.dumps(value).encode()
    sys.stdout.buffer.write(f"Content-Length: {len(body)}\r\n\r\n".encode() + body)
    sys.stdout.buffer.flush()
while True:
    message = read()
    if message is None:
        break
    if message.get("method") == "initialize":
        send({"jsonrpc": "2.0", "id": message["id"], "result": {"capabilities": {}}})
    elif message.get("method") == "textDocument/didOpen":
        uri = message["params"]["textDocument"]["uri"]
        send({"jsonrpc": "2.0", "method": "textDocument/publishDiagnostics", "params": {"uri": uri, "diagnostics": [{"severity": 1, "range": {"start": {"line": 2, "character": 1}}, "message": "boom"}]}})
"#;

    fn python() -> Option<&'static str> {
        ["python3", "python"].into_iter().find(|program| {
            Command::new(program)
                .arg("--version")
                .output()
                .map(|output| output.status.success())
                .unwrap_or(false)
        })
    }

    #[test]
    fn a_language_server_diagnostic_is_formatted() {
        let Some(python) = python() else {
            return;
        };
        let dir = crate::private::ensure_dir;
        let root = std::env::temp_dir().join(format!("typic-lsp-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        dir(&root).unwrap();
        let script = root.join("fake_lsp.py");
        fs::write(&script, FAKE).unwrap();
        let file = root.join("test.txt");
        fs::write(&file, "one\ntwo\nthree\n").unwrap();
        let mut servers = BTreeMap::new();
        servers.insert(
            "fake".to_owned(),
            LspServerConfig {
                command: vec![python.to_owned(), script.display().to_string()],
                extensions: vec!["txt".to_owned()],
            },
        );
        let manager = LspManager::new(servers);
        let result = manager.diagnostics(&root, &file).unwrap().unwrap();
        assert!(result.contains("test.txt:3:2: error: boom"), "{result}");
        let _ = fs::remove_dir_all(&root);
    }
}
