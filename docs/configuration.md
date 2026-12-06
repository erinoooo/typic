# Configuration

Most people never edit a file: `typic setup` writes the provider choice, and the TUI exposes
the common actions. The full reference is
[`config/typic.example.toml`](../config/typic.example.toml).

Settings live at `~/.config/typic/config.toml`, or at `$TYPIC_CONFIG` when set. Unknown keys are
rejected so typos do not silently change behaviour.

## Providers

```toml
[providers.openrouter]
kind = "openai_compatible"
base_url = "https://openrouter.ai/api/v1"
default_model = "anthropic/claude-haiku-5.5"
api_key_file = "/home/you/.config/typic/keys/openrouter.key"
context_window = 1000000
input_price = 1.0
output_price = 5.0
headers = { "x-custom-header" = "value" }
```

`kind` is `openai_compatible` or `anthropic`. Keys come from `api_key_file` or `api_key_env`;
they are never stored in the settings file. `default_provider` chooses the provider for new
chats. `context_window`, `max_output_tokens`, `input_price` and `output_price` come from the
catalogue when setup selects a model.

For an OpenAI-style provider behind an unusual gateway, `headers` adds request headers.
OpenCode Go's `x-opencode-session` header is added automatically.

## Permissions

```toml
[permissions]
fs_read = "allow"   # allow, ask or deny
fs_write = "ask"
exec = "ask"

[[permissions.rules]]
action = "exec"
resource = "cargo test*"
effect = "allow"

[[permissions.rules]]
action = "exec"
resource = "git push*"
effect = "deny"
```

Rules are ordered; the last match wins. `action` is a tool name, a capability (`fs_read`,
`fs_write`, `exec`), or `*`. `resource` is a glob over the path or command.

Session modes cycle with `Shift+Tab`: build, plan, review. Plan and review hide write/exec tools.

## Budgets and audit

```toml
max_cost_usd = 5.0
```

A chat stops starting new turns at the cap; the TUI and web UI warn at 80%. `typic audit <id>`
prints the tool and approval records kept in `~/.local/share/typic/audit.jsonl`.

## Sandbox and network

```toml
[sandbox]
enabled = true
network = "off"            # off, trusted or full
allowed_hosts = ["crates.io", "github.com"]
```

`off` has no network. `trusted` allows only the listed hosts on ports 80/443 through a local
filtering proxy. `full` gives commands the host network; the workspace boundary still holds.
The TUI header names the mode.

## Hooks

```toml
[[hooks.pre_tool]]
command = "echo 'no force-push' >&2; exit 2"
timeout_secs = 10

[[hooks.session_start]]
command = "echo started >> \"$TYPIC_WORKSPACE/.typic-hooks.log\""
```

Events: `session_start`, `pre_tool`, `post_tool`, `stop`. The event is in `TYPIC_EVENT`; a JSON
payload arrives on stdin. A non-zero `pre_tool` hook blocks the call and its stderr is shown to
the assistant. Hooks are trusted global configuration, never read from a project.

## MCP

```toml
[mcp.files]
command = ["npx", "-y", "@modelcontextprotocol/server-filesystem", "/home/you/notes"]
pass_env = ["GITHUB_TOKEN"]

[mcp.remote]
url = "https://mcp.example.com/mcp"
protocol = "2026"          # omit for the legacy initialize handshake
headers = { Authorization = "Bearer ..." }
```

Stdio servers are lazy and persistent for five idle minutes. HTTP servers are stateless.
Tools appear as `mcp__<server>__<tool>` and require the `exec` permission. An MCP server is a
normal host process, not a bubblewrap-sandboxed command, so only configure trusted servers.

## LSP

```toml
[lsp.rust]
command = ["rust-analyzer"]
extensions = ["rs"]
```

The `diagnostics` tool asks the server about one file. Without configuration, Typic detects
`rust-analyzer`, `pyright-langserver`, `typescript-language-server`, or `gopls` on `PATH`.

## Interface

```toml
[ui]
theme = "default"   # default, light, nord or mono

[keys]
palette = "ctrl+k"
help = "f1"
verbose = "f2"
expand = "ctrl+t"
sessions = "ctrl+o"
mode = "shift+tab"
editor = "ctrl+g"
new = "ctrl+n"
model = "ctrl+l"
```

`TYPIC_THEME` overrides the theme; `NO_COLOR` disables colour.

## Project settings

`.typic/config.toml` in a project can tighten permissions and shrink limits. It cannot grant a
new capability or raise a limit. See [`config/project.example.toml`](../config/project.example.toml).

Project instructions come from `AGENTS.md`, `TYPIC.md`, or `CLAUDE.md`, from the repository root
down to the current folder, plus a global file in the Typic config directory.

## Other settings

| Key | Meaning |
|---|---|
| `workspace` | default folder for chats |
| `data_dir` | session storage |
| `socket` | service socket |
| `max_concurrent_turns` | replies running at once |
| `max_connections` | simultaneous service connections |
| `max_iterations` | model round-trips per turn |
| `max_tool_output_bytes` | longest tool output kept |
| `context_budget_bytes` | upper bound on prompt bytes |
| `permission_timeout_secs` | unanswered approval becomes no |
| `tools` | enabled built-in tool names |
