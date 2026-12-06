# Architecture

Typic is a service with clients, not a single application.

```
TUI ─┐
Web ─┤        JSON Lines over a Unix socket (or authenticated TCP)
CLI ─┼──────────────► typic-service ──► typic-core ──► provider
ACP ─┘                       │                │
                             │                ├── tools
                             │                └── sessions
                             └── storage / undo / audit / hooks / jobs / LSP / MCP
```

## Crates

| Crate | Responsibility |
|---|---|
| `typic-core` | Turn loop, message/session types, tools, permissions, runtime traits |
| `typic-providers` | OpenAI-compatible and Anthropic clients, offline echo provider |
| `typic-protocol` | Wire types, framing, blocking client, JSON Schema, SDK foundation |
| `typic-service` | Sessions, sockets, persistence, configuration, MCP, hooks, jobs, LSP |
| `typic-cli` | `typic` TUI, setup, web UI, `exec`, `acp`, doctor, service launcher |

## The turn loop

1. A client sends `send_message`.
2. The service claims the session, records a turn checkpoint, and starts a worker thread.
3. The runtime loads project instructions and the skill index, and asks the provider for a
   response with the current tool specs.
4. Tool calls are validated, checked by policy (and `pre_tool` hooks), approved or refused,
   executed, and recorded.
5. The loop repeats until the model answers without tools, the iteration limit is reached, or
   the turn is cancelled.
6. Every message is appended to durable storage as it is committed. Model timings and token
   counts are stored with assistant messages.

Events (`text_delta`, `tool_call_*`, `permission_requested`, `plan_updated`, `cost_updated`,
`turn_finished`, …) stream to every subscribed client. A reconnect subscribes again and reads
history; events are not replayed.

## Sessions

A session stores:

- fixed identity: id, workspace, provider, model, creation time
- mutable metadata: title, mode, plan, parent, checkpoints, cost
- messages: user, assistant, tool results, summaries, attachments

History is JSON Lines: one private file per session, first line metadata, then one message per
line. Append-only writes are repaired on a torn tail. Title and metadata updates rewrite the
header atomically. Undo snapshots and redo records live beside the file.

Sessions are independent. A busy session rejects conflicting operations rather than blocking
the whole service.

## Protocol

The protocol is documented in [`protocol.md`](protocol.md). It is JSON Lines over a Unix socket.
An optional TCP transport requires a bearer-token line before the normal frames. Frames are
bounded; slow clients are disconnected instead of buffered forever.

The wire types are the public contract. `typic protocol schema` generates
[`protocol.schema.json`](protocol.schema.json), and the Python/TypeScript clients in [`../sdk`](../sdk)
are small reference consumers.

## Tools and permissions

Built-in tools are optional and capability-gated:

| Capability | Tools |
|---|---|
| `fs_read` | read, list, search, glob, diagnostics, jobs output/list, plan, subagent |
| `fs_write` | write, edit, patch |
| `exec` | shell, background shell, MCP tools, job kill |

Plan/review sessions only advertise read tools. Permission rules are ordered and enforced in the
runtime. Commands are additionally sandboxed with bubblewrap and a network policy.

## Background jobs and subagents

Background jobs run the same sandboxed `exec` tool on a worker thread and store status/output in
the session. Subagents are read-only child sessions with a fresh context; they return a summary
and cannot spawn further subagents.

## Context management

The prompt budget comes from the model's context window, capped by configuration. Older turns
are summarized when the budget is reached; project instructions, the plan and loaded skills are
kept. `/compact` forces a summary. Attachments are stored as bounded base64 content.

## MCP, LSP, hooks

- MCP: legacy and 2026 stateless requests, stdio and Streamable HTTP, lazy persistent stdio.
- LSP: one server start per diagnostics request, bounded messages and timeout.
- Hooks: trusted global shell commands with JSON stdin, a timeout, and a blocking `pre_tool`
  result.

## Resource goals

- native binary, no runtime
- lazy initialization for optional integrations
- no polling when idle
- bounded queues, output, frames, search results and attachments
- idle integration processes stop when no longer needed

macOS and Windows are not supported yet because commands use bubblewrap and the service uses
Unix sockets.
