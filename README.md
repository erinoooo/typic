<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/banner-dark.svg">
  <source media="(prefers-color-scheme: light)" srcset="assets/banner-light.svg">
  <img src="assets/banner-dark.svg" alt="Typic — less harness, more work." width="100%">
</picture>

# Typic

[![CI](https://github.com/erinoooo/typic/actions/workflows/ci.yml/badge.svg)](https://github.com/erinoooo/typic/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/erinoooo/typic)](https://github.com/erinoooo/typic/releases)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/rust-1.85%2B-orange.svg)](https://www.rust-lang.org)

**A quiet AI coding agent for your terminal.**

Typic reads and changes files in the folder you are working in, runs commands in a sandbox, and
asks before it does anything.

It is one native binary with a service at its centre: the terminal interface, the browser
client, headless mode, and the editor adapter all speak the same open protocol. There is no
runtime to install, no index to build, and no background work when nothing is happening.

The harness should not compete with the work. That is the whole design.

## Why Typic

- **Small by design.** One native binary, no Node runtime, no bundled browser, no always-on
  index.
- **Service, not a monolith.** The TUI, web UI, `typic exec`, and `typic acp` all use the same
  documented protocol.
- **Safe defaults.** Commands run in a bubblewrap sandbox; network access is off, trusted, or
  fully open; file tools stay inside the project; credential-looking files are refused.
- **Real agent workflow.** Surgical edits, search, project rules, plan mode, todos, subagents,
  checkpoints, rewind/redo, background jobs, LSP diagnostics, skills, custom commands, hooks,
  and MCP.
- **Bring your own model.** OpenAI-compatible services, Anthropic, local servers, and
  OpenCode Go.

## Features

- Surgical `edit_file` and multi-file `apply_patch`
- `grep`, `glob`, numbered reads, and project-wide search
- `AGENTS.md` / `TYPIC.md` / `CLAUDE.md` instructions with a 32 KiB budget
- Build, plan, and review modes; visible plans and todos
- Checkpointed rewind and redo, session fork, rename, search, and resume
- Image/PDF attachments from the TUI, browser, or `typic exec`
- Permission rules, cost caps, audit history, and read-only modes
- Background shell jobs and LSP diagnostics
- Custom commands, Agent Skills paths, lifecycle hooks, and subagents
- Persistent stdio and Streamable HTTP MCP, including the 2026 stateless path
- `typic exec` with JSON/JSONL output, `typic acp` for editors, and `typic web`
- Generated protocol schema plus Python and TypeScript clients

## Get started

One line on Linux:

```sh
curl -fsSL https://raw.githubusercontent.com/erinoooo/typic/main/install.sh | sh
```

It installs the latest release to `~/.local/bin/typic` and verifies the published checksum.
Set `TYPIC_INSTALL_DIR=/some/dir` to install elsewhere, or `TYPIC_VERSION=0.6.0` to pin a
release.

Or download the tarball yourself:

```sh
curl -L -o typic.tar.gz \
  https://github.com/erinoooo/typic/releases/latest/download/typic-linux-x86_64.tar.gz
tar -xzf typic.tar.gz
install -Dm755 typic ~/.local/bin/typic
```

Or build from source. You need Rust 1.85 or newer:

```sh
cargo build --release
install -Dm755 target/release/typic ~/.local/bin/typic
```

Now go to any project folder and run:

```sh
cd ~/projects/my-app
typic
```

Commands need [bubblewrap](https://github.com/containers/bubblewrap) on Linux, which provides
the `bwrap` program (`sudo apt install bubblewrap`, or your distribution's equivalent). Without
it, Typic still reads and changes files in the folder, but it does not run commands. The chat
header says whether commands are sandboxed.

The first time, Typic opens a provider page and asks as little as it can:

- **Online services** come from [models.dev](https://models.dev), a public catalogue of a few
  hundred services and their models. Typic downloads it when the page opens, keeps a trimmed
  copy for a day in `~/.cache/typic/models.json`, and uses that copy when you are offline.
- **A key you already have is kept unless you change it.** Services whose key is saved, or set
  in your environment (such as `ANTHROPIC_API_KEY` or `OPENROUTER_API_KEY`), are listed first.
  Their key page says a saved key is in use; Enter keeps it, a new key replaces it, and
  typing `/delete` removes it. You are asked for a key only when none is found, or when the
  service turns the one it found down.
- **Models come with their details.** Each one shows its context size, its price per million
  tokens and what else it can do, newest first; type to filter. Only models that can use
  tools are listed, because Typic works through tools. A name that is not listed can be typed.
- **Services on this computer** (Ollama, LM Studio, llama.cpp, vLLM) and any other
  OpenAI-compatible address are asked directly, including their own APIs for each model's
  context size, so nothing needs typing there either.

Choosing a model saves it with its context size and reply limit, and you're chatting. There
are no config files to write and no second program to start; Typic starts its own background
service. When a provider already has a key, the key page says so: Enter keeps it, a new key
replaces it, and typing `/delete` removes it. Custom provider headers can be set with
`headers` in the settings file (OpenCode Go's session header is filled in automatically).

## Everyday use

| To do this | Type |
|---|---|
| Start a chat in this folder | `typic` |
| Continue the latest chat in this folder | `typic -c` |
| See your chats | `typic sessions` (unused empty sessions are hidden) |
| Open an earlier chat | `typic resume 1a2b` (the first few characters of its id) |
| Delete a chat | `typic delete 1a2b` |
| Add or switch the AI service or model | `typic setup` (or `/model` inside a chat) |
| Run one prompt without the TUI | `typic exec "summarise this repo"` (or `typic -p`) |
| Use Typic from an editor | `typic acp` (Agent Client Protocol over stdio) |
| Accept authenticated TCP clients | `typic serve --listen 127.0.0.1:7333 --token-file PATH` |
| Check settings, sandbox and service | `typic doctor` |
| Choose what commands may reach on the network | `typic network off`, `trusted` or `full` |
| Open your chats in a browser | `typic web` (prints a link with an access token) |
| Show tool and approval records | `typic audit 1a2b` |
| Print the protocol schema | `typic protocol schema` |
| List the skills available in this folder | `typic skills` |
| Stop the background service | `typic stop` |

Keys inside a chat:

| Key | Does |
|---|---|
| Enter | send your message (messages typed during a reply wait their turn) |
| Ctrl+J | new line in your message |
| Esc or Ctrl+C | stop the reply that is running (when idle, Ctrl+C leaves) |
| Ctrl+K | every command, searchable, including search, undo, network and forget |
| `/` | show commands as you type; ↑/↓ chooses one, Tab inserts it |
| Ctrl+G | edit the current prompt in `$EDITOR` |
| Ctrl+O | your chats in this folder (Tab shows all folders) |
| Shift+Tab | cycle build, plan and review modes |
| @ | pick a file to attach; type part of its path |
| F1 | help |
| F2 | verbose: show reasoning and tool output |
| Ctrl+T | open or fold every block on screen |
| Click a `▸` line | open it (or fold it again, from a `▾` line) |
| Mouse wheel, PgUp / PgDn | scroll the conversation |
| ↑ / ↓ | bring back messages you sent |

Commands: `/new` (another chat in this folder), `/model` (change the service or model
without losing this chat), `/resume` (open another chat in this folder; Tab shows every folder), `/plan`, `/build` and `/review`
(change what the agent may do), `/rewind` (take back the last turn and its file changes),
`/diff` (uncommitted changes), `/rename` (name this chat), `/fork` (copy this conversation
into a new chat), `/compact` (summarise older turns
now), `/status` and `/context`, `/init` (write a starter `AGENTS.md`), `/verbose` (same as
F2), `/expand` (same as Ctrl+T), `/stats` (time, speed, tokens, cost and context for this
chat), `/copy` (put the last reply on the clipboard), `/export` (save this chat as markdown
in `~/.local/state/typic/exports`, readable only by you), `/undo` (take back the last file
change), `/quit`. Every one of them is in the command palette, Ctrl+K. Custom commands from
`.typic/commands/*.md` are also available by name.

Mouse support is on, so the terminal's own selection needs the Shift key held while you drag
(most terminals). `/copy` uses the terminal's clipboard escape, which most modern terminals
support, including over SSH; if yours does not, `/export` keeps the whole chat.

Keys can be remapped in `[keys]` in the settings file; see
[`config/typic.example.toml`](config/typic.example.toml). `[ui] theme` selects `default`,
`light`, `nord` or `mono`.

For scripts and CI, `typic exec "prompt"` runs one turn without the TUI. Add `--json` for JSON
Lines events and a final result object, `--session <id>` to reuse a chat, `--continue` for the
latest one in this folder, and `--yes` to let tools run without asking. Without `--yes`,
headless runs deny tools. `typic doctor` checks the settings, `bwrap`, and the service.

## Reading a reply

- **Markdown** is drawn as it is meant to look: headings, bold, italic, strikethrough, `code`,
  lists (numbered, bulleted, nested, and task lists), quotes, links, tables, footnotes,
  fenced code blocks with their language, and rules. Maths is shown as written, between
  its `$` signs, in code style rather than typeset.
- **Each turn reads top to bottom**: your message, marked `›`, then the steps Typic took, one
  line each (`✓ read README.md`, `✕ run cargo test` with the reason under it), then its answer.
- **Each turn ends with one quiet footer** such as `2.31s   58 tok/s   134 out`: the time and
  output of every model call in the turn together. Counts marked with `~` are estimates, for
  providers that send no usage figures. Click the footer for the full breakdown; the header
  shows how full the context window is.
- **Verbose mode** (F2) adds the model's reasoning and each step's output. Both are folded to a
  `▸` line, so the conversation stays short until you open one.
- **Refusals are marked `⊘`.** A command that the policy rules out, such as `sudo`, never runs
  and is never offered for approval. It is shown apart from a command that ran and failed (`✕`).
- **Colour means attention.** Ordinary work is grey and the terminal's own text colour; teal
  marks what you wrote, amber what waits for you, red what broke. Nothing paints a background,
  so the screen reads on dark and light terminal themes alike.

## Approvals

Typic can look at files in its folder without asking. Changing files and running commands
need your say-so:

```
┃ ◆ typic wants to run a command
┃   npm test
┃
┃ y allow      a always, this folder    n not now
── ⠋ running npm test ──────────────────────────────
› ask about this folder, or type / for commands
```

Answer `a` to stop being asked about that kind of action for this folder. Pressing Enter means
no. The question shows what the change would do: for a file write, the lines it adds and
removes. `a` is remembered for the folder, so it holds in the next chat there too; `/forget`
(or the palette) takes it back.

Every file write is recorded before it happens, so `/undo` (or the palette, or the browser's
Undo button) takes back the most recent one. `/rewind` takes back the most recent turn and the
files it changed; `/redo` puts both back. Changes made by commands are not recorded.

For finer control, add ordered `[[permissions.rules]]` to the settings file. Each rule has an
`action` (a tool, a capability, or `*`), an optional glob `resource` (a path or command), and
an `effect` (`allow`, `ask` or `deny`). The last matching rule wins; for example, allow
`cargo test*` while still asking for other commands.

## Extending Typic

- **Project settings.** `.typic/config.toml` can tighten permissions and shrink iteration or
  context limits for that folder. It cannot grant a capability or raise a limit; project
  rules that would allow something new are ignored.
- **Project instructions.** Typic reads `AGENTS.md` from the repository root down to the
  folder you started in, plus a global `AGENTS.md` in the Typic config folder. `TYPIC.md` is
  also read, and `CLAUDE.md` is a fallback when a directory has no `AGENTS.md`. The combined
  text is capped at 32 KiB. `/init` inspects the repository and writes a starter file; run it
  once per project. Instructions are context, not policy: permissions still apply.
- **Commands.** Put Markdown files in `.typic/commands/` (project) or the `commands` folder
  next to your settings file (global). The file body is the prompt; `$ARGUMENTS` is the whole
  argument string and `$1`…`$9` are positional arguments. Optional frontmatter:
  `--- description: ... ---`. Run one with `/deploy staging`.
- **Skills.** A skill is a folder with a `SKILL.md` file. Its first lines give a `name` (optional,
  defaults to the folder name) and a `description`, between `---` lines; the rest is the
  instructions. Typic searches `.typic/skills`, `.agents/skills` and `.claude/skills` in the
  project and its ancestors, plus the user's skills folder. The assistant sees only names and
  descriptions and loads one with the `load_skill` tool when the task matches. A skill grants
  nothing by being installed.
- **Subagents.** The `task` tool runs a read-only research subagent in its own context and
  returns only a summary. It cannot edit files or run commands, and it cannot start another
  subagent.
- **MCP servers.** Add a `[mcp.<name>]` section in the settings file with the `command` that
  starts the server, or a `url` for a Streamable HTTP server. Stdio servers start lazily and
  stay alive between calls until five idle minutes have passed. Set `protocol = "2026"` for
  the stateless 2026-07-28 revision (the `server/discover` path); omit it for legacy servers. Its tools appear as
  `mcp__<name>__<tool>` and need the `exec` permission. A stdio server gets a minimal
  environment (not Typic's API keys); use `pass_env = ["NAME"]` to forward a variable it
  needs, or `[mcp.<name>.env]` for a value. HTTP servers accept `headers`. An MCP server is a
  normal program, not a bubblewrap-sandboxed command, so only configure servers you trust
  with the host's files. Stateful stdio servers keep their process between calls; remote HTTP
  servers are stateless.
- **Cost budget.** `max_cost_usd` in the settings stops new turns in a chat after that spend.
  The TUI and web UI show the running cost and warn at 80%.
- **Background jobs.** The assistant can start a sandboxed command with `exec_background`,
  keep working, then read it with `job_output`, stop it with `job_kill`, or list jobs with
  `job_list`.
- **Diagnostics.** The `diagnostics` tool asks the project's language server for errors and
  warnings after an edit. Configure servers in `[lsp.<name>]`; rust-analyzer, pyright,
  typescript-language-server and gopls are detected on `PATH` by default.
- **Hooks.** Add `[[hooks.pre_tool]]`, `[[hooks.session_start]]`, `[[hooks.post_tool]]` or
  `[[hooks.stop]]` in the settings file. Each has a `command` and a `timeout_secs`; the event
  is in `TYPIC_EVENT`, and a JSON payload arrives on stdin. A `pre_tool` hook that exits
  non-zero blocks the call; stderr is shown to the assistant. Hooks are trusted commands from
  your global settings, never from a project.
- **Anthropic.** Choose Anthropic in `typic setup`, or write a `kind = "anthropic"` provider.
- **Other services.** Setup lists only services whose published protocol this client speaks
  (OpenAI-compatible or Anthropic). A service that needs a different protocol, OAuth, or
  several fields of credentials can still be added as a custom provider only if it accepts
  one of those protocols; unusual header requirements can be set with `headers`.
- **Long chats.** The context budget comes from the model's window, capped by
  `context_budget_bytes`. When the older part of the conversation would overflow it, that part
  is summarised and the summary is kept with the chat; project instructions, the current plan
  and loaded skills stay in context. `/compact` forces a summary now.

## In an editor

`typic acp` speaks the Agent Client Protocol v1 on stdin/stdout. Point an ACP client (Zed,
JetBrains, VS Code ACP integrations, Neovim/Emacs plugins) at that command; it starts the
service itself and translates sessions, streaming text, tool calls, plans and permission
questions. The editor owns the interface; Typic still owns tools, sandboxing and history.

## In a browser

`typic web` starts a page on this computer, at a link it prints with an access token. The token
is exchanged once for an HttpOnly cookie, and the address bar is cleaned, so later requests do
not carry it in the URL. It listens on 127.0.0.1 only. Keep the window open while you use it;
press Ctrl+C to stop it.

The page has three columns: your chats and search on the left; the conversation in the middle,
with each run of steps folded into one line ("3 steps: Read, Run") that opens to show what ran;
and details on the right: the folder, what commands may reach, how full the context is, what the
chat has cost at the prices models.dev lists, the files it changed, and Undo. The header shows the
context use and cost at a glance, and the message box names the model.

The paperclip attaches images or PDFs; they are stored under `.typic/uploads` in the chat's
folder and sent with the next message, like `@` attachments in the TUI. The page follows your
system's light or dark setting. On a narrow window or a phone the chat
list moves into a drawer behind the Chats button, and a question docks above the message box;
`y`, `a` and `n` answer it from the keyboard.

## Scope and safety

- **A chat only reaches its own folder.** Files are read and written only inside the folder
  the chat was started in. Commands run in a sandbox (bubblewrap) that can see that folder,
  mounted at `/work`, and the system programs, and nothing else: your home folder, other
  projects, and the host's `/tmp` are not there. If the folder contains Typic's own settings and keys, or credential folders such as
  `.ssh` or `.aws`, commands cannot see those either.
- **Commands' network access has three modes**, set with `typic network`:
  - `off` (the default): commands have no network at all.
  - `trusted`: commands reach only the hosts on a list, on web ports (80 and 443), and any
    other connection is refused with a message the command can read. The list covers package
    registries, code forges, and language documentation, and you can replace it with your own
    `allowed_hosts` in the settings file. Traffic goes through a filter that runs on this
    computer, and the sandbox has no other route out, so a program that ignores proxy settings
    simply cannot connect.
  - `full`: commands use the network the way any program on this computer does. The folder
    boundary still holds in this mode; only the network is open.
  The chat header names the mode; `full network` is amber.
- **Suspicious commands are refused before anything runs**, including `sudo`, commands that
  reach for paths outside the folder, and commands that touch devices or system settings. They
  are never offered for approval. The sandbox enforces the same boundary when the rules are
  bypassed.
- **Your API key** is saved in a private file that only your user account can read.
- **Attachments are bounded.** Images and PDFs are read from the chat's folder, limited to
  8 MiB each and 24 MiB together, and stored with the chat history. The file tools still
  refuse credential-looking files, including when named as attachments.
- **Credential-looking files are not read by tools.** `.env*`, `*.pem`, `*.key`, SSH/GPG/AWS
  material, `credentials*`, `.npmrc` and `.pypirc` inside the workspace are refused by the
  file and search tools. `.env.example` and similar templates are allowed. Commands still run
  in the sandbox, so they can see the workspace; the file-tool rule is about what is sent to
  the model.
- **Typic will not start a chat in `/`**, the root of the disk.

## When something goes wrong

- **"The AI service did not accept your key"**: run `typic setup` and enter it again.
- **"Could not reach the AI service"**: check your connection, or that your local model
  (for example Ollama) is running.
- **The background service will not start**: run `typic doctor`; it checks the settings,
  sandbox and service. The last lines of the service log are also shown. The full log is in
  `~/.local/state/typic/typic.log`.
- **Start over**: delete `~/.config/typic` and run `typic` again. Your chats are kept.
- **Remote clients**: start `typic serve --listen 127.0.0.1:7333 --token-file PATH` and give
  clients the token. Plain TCP is unencrypted; keep it on loopback or put it behind a tunnel.

---

## Documentation

- [Installation and updates](docs/install.md)
- [Configuration reference](docs/configuration.md)
- [Architecture](docs/architecture.md)
- [Development and release process](docs/development.md)
- [Protocol specification](docs/protocol.md)
- [Roadmap](docs/roadmap.md)
- [Identity and voice](docs/identity.md)
- [Python and TypeScript clients](sdk/README.md)

## For developers

Typic is split into a service and clients, which talk over a documented protocol.

| Crate | Responsibility |
|---|---|
| `typic-core` | The turn loop, tools, permissions, and the `Provider`, `Tool`, `Host` and `SessionStore` traits. |
| `typic-providers` | Model backends. The OpenAI-compatible client and the offline `echo` demo. |
| `typic-protocol` | The wire types, framing, and a blocking client. Specified in [`docs/protocol.md`](docs/protocol.md). |
| `typic-service` | Sessions, the socket server, JSON Lines storage, and configuration. |
| `typic-cli` | The `typic` program: the full-screen interface (`tui/`), the provider catalog, settings, and the service launcher. `typic serve` runs the service in the foreground. |

The design goals are in [`CLAUDE.md`](CLAUDE.md). The example settings file, with every
option explained, is [`config/typic.example.toml`](config/typic.example.toml). Project-local
settings are documented in [`config/project.example.toml`](config/project.example.toml).

For client authors, [`docs/protocol.schema.json`](docs/protocol.schema.json) is generated by
`typic protocol schema`; small Python and TypeScript clients live in [`sdk/`](sdk/).

Settings live in `~/.config/typic/config.toml` (or `$TYPIC_CONFIG`). API keys are read from
their own files, never from the settings file. `TYPIC_SOCKET` moves the service socket.

```sh
cargo test --workspace
cargo clippy --workspace --all-targets
```

The tests cover the turn loop with scripted models, every built-in tool (including path
escapes, files beside the folder, loopback network access, and process cancellation), the
OpenAI-compatible client over a real socket with streamed reasoning, the service over a Unix
socket (streaming, reasoning and timing, busy rejection, cancellation, approvals, refusals
that never ask, folders, slow clients, the handshake), the storage format including torn
writes, and the terminal interface: markdown layout, verbose blocks, click targets, and the
export. Its event handling, approval routing, history paging, and rendering are covered by
unit and screen tests; a real terminal session is still exercised by hand.

### Not built yet

- Native macOS and Windows support: commands use bubblewrap, which is Linux-only, and the
  service uses Unix sockets.
- Optional MCP extensions such as Tasks, Skills over MCP, and Apps. The core 2026 stateless
  MCP path is implemented.

## License

MIT. See [LICENSE](LICENSE).
