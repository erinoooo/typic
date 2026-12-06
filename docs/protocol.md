# Typic protocol, version 1

This document specifies the public protocol that Typic clients use to talk to the
service. The `typic` program is the official client and starts the service itself. It uses only this protocol, so
any capability it has is available to third-party clients too.

## Transport

- **Socket:** a Unix domain socket. The default path is `$TYPIC_SOCKET`, else
  `$XDG_RUNTIME_DIR/typic/typic.sock`, else `~/.local/state/typic/typic.sock`. If that path
  is too long for the kernel (107 bytes), `$TMPDIR/typic-$USER/typic.sock` is used. Clients
  and the service must agree on the path; the `typic` program does this for you.
- **Access control:** the socket is created with mode `0600` inside a `0700` directory.
  Only the owning user can connect.
- **TCP (optional):** `typic serve --listen ADDR --token-file PATH` also accepts TCP. The first
  line must be the bearer token from the file, then the normal JSONL protocol begins. The token
  is compared before any frame is read. Plain TCP has no transport encryption; use it on
  loopback or through a tunnel. The Unix socket remains available.
- **Framing:** JSON Lines. Each frame is one UTF-8 JSON object followed by `\n`. Blank
  lines are ignored. A frame may be at most **1 MiB** including the newline. A larger
  frame is refused and the connection closes.
- **Ordering:** frames are delivered in the order they are written on a connection.
  Responses and events share one stream, so a client must match responses to requests
  by `id` and treat everything else as an event.

## Connection lifecycle

1. The client connects and sends `hello` as its **first** request. Anything else first
   returns `handshake_required` and closes the connection.
2. The service answers with its protocol version. A client asking for a version the
   service does not speak receives `version_mismatch` and the connection closes.
3. The client makes requests and optionally subscribes to sessions.
4. Either side may close the connection at any time. Closing does not stop the service
   or any turn in progress. Turns run to completion, and the service removes the
   connection's subscriptions.

A client that reconnects should subscribe again, then call `get_history` to rebuild its
view. Events that occurred while disconnected are not replayed.

## Client frames

```json
{"id": 7, "method": "send_message", "session_id": "abc", "text": "hi"}
```

`id` is chosen by the client. It must be unique among that client's in-flight requests.
The service echoes it in the response.

| `method` | Parameters | Result |
|---|---|---|
| `hello` | `protocol_version` (u32), `client` (string, free-form name) | `{protocol_version, service_version}` |
| `status` | none | `{service_version, protocol_version, active_turns, max_concurrent_turns, default_provider, providers[], tools[], sandbox}`. `sandbox` says whether commands run in a sandbox, and if not, why. When they do, it names the network mode: `network off`, `network trusted (N hosts)` or `network full`. |
| `list_sessions` | none | `{sessions: SessionInfo[]}`, newest first. At most 1000 sessions and about 512 KiB are returned; the list is an aid, not an export. |
| `create_session` | `title?`, `provider?`, `model?`, `workspace?` | `{session: SessionInfo}`. `workspace` is the folder the chat's file tools work in; it must exist. Default: the service's default folder. |
| `get_session` | `session_id` | `{session: SessionInfo}` |
| `rename_session` | `session_id`, `title` | `{session: SessionInfo}`. Renaming is allowed during a turn. |
| `set_session_model` | `session_id`, `provider`, `model` | `{session: SessionInfo}`. Refused with `busy` during a turn; history is kept. |
| `set_session_mode` | `session_id`, `mode` (`build`, `plan` or `review`) | `{session: SessionInfo}`. Refused while a turn runs. |
| `fork_session` | `session_id`, `title?` | `{session: SessionInfo}`. Copies the history into a new chat with `parent_id` set. |
| `compact_session` | `session_id` | `{}`. Summarises older turns now. |
| `audit` | `session_id`, `limit?` | `{records: []}`. Structured tool and approval records, newest first. |
| `rules` | none | `{rules: []}`. The ordered permission rules currently in force. |
| `rewind_session` | `session_id`, `message_index?`, `files?` (default true) | `{to_message, files[]}`. With no index, removes the most recent turn. Restores files changed since that turn when `files` is true. |
| `redo_session` | `session_id` | `{restored_messages, files[]}`. Restores the messages and files removed by the last rewind. |
| `diff` | `session_id` | `{diff, unavailable}`. The folder's uncommitted Git diff, bounded to 256 KiB. |
| `get_history` | `session_id`, `offset?` (default 0), `limit?` (default 100, max 1000) | `{session_id, total, offset, messages[], next_offset?}`. During a turn it returns the messages as they stood when the turn began; the turn itself arrives as events. |
| `subscribe` | `session_id` | `{session: SessionInfo}`. Starts event delivery on this connection. If a `permission_requested` question is waiting for an answer, it is sent to this connection straight away, with its original `seq`, so a client that opens a chat mid-turn can answer it. |
| `unsubscribe` | `session_id` | `{}` |
| `send_message` | `session_id`, `text` (1 to 64 KiB, not blank) | `{}` once the turn is **accepted**. Progress arrives as events. `@path` mentions are expanded by the service into bounded file contents before the turn starts. |
| `cancel` | `session_id` | `{cancelled: bool}`. `false` when no turn was running. |
| `permission_reply` | `session_id`, `request_id`, `allow` (bool), `remember?` (bool, default false) | `{}`. With `remember` and `allow`, the capability is approved for the rest of this session's folder and saved for future chats there. |
| `shutdown` | none | `{}`. The service stops after sending this reply. Sessions are saved as they go. |
| `delete_session` | `session_id` | `{}`. Refused with `busy` during a turn. |
| `undo` | `session_id` | `{path}`: the file the most recent change restored, or `null` when there is nothing to undo. Refused with `busy` during a turn. File changes made by `write_file`, `edit_file`, `apply_patch` and deletions are recorded. |
| `search_chats` | `query` | `{hits: [{session_id, title?, workspace, snippet}]}`: chats whose messages contain the text, ignoring case, newest first, at most 50. |
| `forget_approvals` | `session_id` | `{}`. Forgets the "always" answers given for the chat's folder, in the file and in every chat open there. |
| `set_network` | `mode` (`off`, `trusted` or `full`) | `{mode, sandbox}`. Changes what commands started from now on may reach. Refused when commands are off, or when `trusted` needs a relay this build cannot start. |

### Objects

**SessionInfo**: `{id, title?, provider, model, created_ms, workspace, context_window?, input_price?, output_price?, cost_usd, budget_usd?, mode, plan[], parent_id?, busy}`. `title` is taken from the first message of the chat the first time it is used, unless `create_session` gave one.
`busy` is true while a turn is running. `created_ms` is milliseconds since the Unix epoch.
`workspace` is the absolute path of the chat's folder, fixed when the chat is created, and is
the only folder the chat's commands and file tools can reach. `context_window` is the model's
context size in tokens, present only when the settings state it.

`create_session` refuses `/` (the root of the disk) and system folders such as `/proc`,
`/sys`, `/dev`, `/etc`, `/boot` and `/run` with `invalid_request`. A chat's commands run with
that folder mounted at `/work`; hidden host paths (Typic's settings, keys, sessions and usual
credential folders) are unavailable to both file tools and commands.

**Message** (tagged by `role`):
- `{"role":"system","content"}`
- `{"role":"user","content","attachments?":[{name,mime}]}`
- `{"role":"assistant","content","reasoning?","tool_calls?":[{id,name,arguments}],"stats?"}`
- `{"role":"tool","call_id","name","content","is_error"}`

`reasoning` is the model's reasoning trace, when the provider exposes one. `stats` is a
**ModelStats** for that response: `{ttft_ms?, total_ms, input_tokens, output_tokens, estimated}`.
`ttft_ms` is the time to the first streamed token. `estimated` is true when the token counts
were estimated from text length, because the provider sent no usage figures.

A refused tool call has `is_error: true`, and its `content` starts with `blocked: `. It was
refused by the command policy or the sandbox before anything ran, so it is not an ordinary
failure.

Long fields in history are truncated to 64 KiB, with a marker showing how many bytes were
omitted. Storage keeps the full text. A history page carries at most about 256 KiB of
message bodies, so `next_offset` may be present even when `limit` was not reached.

## Server frames

### Responses

```json
{"type": "response", "id": 7, "result": {}}
{"type": "response", "id": 7, "error": {"code": "busy", "message": "..."}}
```

Exactly one of `result` or `error` is present.

| `code` | Meaning |
|---|---|
| `invalid_request` | Malformed parameters, or a bad session id. |
| `handshake_required` | The first request was not `hello`. |
| `version_mismatch` | Unsupported `protocol_version`. |
| `not_found` | Unknown session or permission request. |
| `busy` | The session has a turn running, so this operation is refused until it finishes. |
| `too_many_turns` | The service is at its concurrent-turn limit. Retry shortly. |
| `unknown_provider` | `provider` is not configured. |
| `already_exists` | A session with this id already exists. |
| `internal` | Unexpected failure. The service logged details. |

Clients should treat unknown codes as generic failures.

A frame that cannot be parsed has no usable `id`, so the error response carries `id: 0`.
Clients should not use `0` for their own requests.

### Events

```json
{"type": "event", "session_id": "abc", "seq": 12, "event": {"type": "text_delta", "text": "Hel"}}
```

Events are sent only to clients subscribed to the session. `seq` increases by one for
each event the service produces for that session. It is not a global counter, and a
client should not assume it starts at any particular value.

| `event.type` | Fields | When |
|---|---|---|
| `turn_started` | none | A turn has begun. |
| `text_delta` | `text` | Streamed model text, in order. |
| `reasoning_delta` | `text` | Part of the model's reasoning, when the provider streams it. Shown apart from the answer, and may be absent entirely. |
| `tool_call_started` | `call_id`, `tool`, `arguments` | The model requested a tool. `arguments` may be previewed (64 KiB). |
| `permission_requested` | `request_id`, `call_id`, `tool`, `capability`, `summary`, `preview?` | A tool needs approval. Answer with `permission_reply`. `preview` shows what the call would change: for a file write, a line diff with `+` and `-` lines. |
| `permission_resolved` | `request_id`, `allowed` | The request was answered, timed out, or cancelled. |
| `tool_call_finished` | `call_id`, `tool`, `is_error`, `output` | The tool finished. `output` is previewed (64 KiB). An `output` that starts with `blocked: ` with `is_error` set was refused before it ran (see above). |
| `model_call` | `ttft_ms?`, `total_ms`, `input_tokens`, `output_tokens`, `estimated` | Timing and token counts for one model response, sent once when the response is complete. See **ModelStats**. |
| `turn_finished` | `outcome`, `message?` | The turn ended. `outcome` is `completed`, `cancelled`, `max_iterations` or `failed`. |
| `plan_updated` | `steps[]` | The agent replaced its task plan. |
| `session_renamed` | `title` | The chat was renamed, possibly by another client. |
| `model_changed` | `provider`, `model` | The chat switched models in place. |
| `mode_changed` | `mode` | The chat switched between build, plan and review. |
| `revert_committed` | `to_message`, `files[]` | A rewind restored files and/or removed later turns. |
| `redo_committed` | `restored_messages`, `files[]` | A redo restored messages and files. |
| `cost_updated` | `cost_usd`, `budget_usd?`, `warning` | The chat's running cost changed; `warning` is true at 80% of the cap. |

`turn_finished` is always the last event of a turn. The session is released before this
event is sent, so a client may send its next message as soon as it arrives.

## Turn semantics

- Only one turn may run per session. A `send_message` during a turn returns `busy`.
- Each user message is recorded before the model is called, and each assistant and tool
  message is recorded as it completes. A crash loses at most the message being written.
- A cancelled turn discards any partial model output that was not yet complete. Every
  tool call the model requested still gets a tool message, marked as skipped, so the
  history stays valid for the next turn.
- Tool calls run in the order the model requested them.

## Permissions

A tool belongs to a capability: `fs_read`, `fs_write` or `exec`. Each capability has a
policy of `allow`, `ask` or `deny`. The service enforces this, not the model.

When a capability is `ask`, the service emits `permission_requested` to the session's
subscribers. Any subscribed client may answer with `permission_reply`; a client that is not
subscribed is refused. An approval with `remember: true` covers later requests for the same
capability **for the session's folder**, and is saved so a new chat in that folder does not ask
again; `forget_approvals` removes those folder grants. The request is denied if:

- no client is subscribed to the session, which denies immediately;
- the answer does not arrive within the configured timeout (default 300 s);
- the turn is cancelled while waiting.

## Flow control

Each connection has a bounded outbound queue of 1024 frames. If a client stops reading
and the queue fills, the service closes that connection. It does not buffer without
limit, and a slow client cannot delay a turn. A client that is disconnected this way
should reconnect, subscribe, and call `get_history` to resynchronise.

## Example

```
-> {"id":1,"method":"hello","protocol_version":1,"client":"example"}
<- {"type":"response","id":1,"result":{"protocol_version":1,"service_version":"0.4.1"}}
-> {"id":2,"method":"create_session","provider":"echo"}
<- {"type":"response","id":2,"result":{"session":{"id":"s1","title":null,"provider":"echo","model":"echo","created_ms":1700000000000,"busy":false}}}
-> {"id":3,"method":"subscribe","session_id":"s1"}
<- {"type":"response","id":3,"result":{"session":{"id":"s1","title":null,"provider":"echo","model":"echo","created_ms":1700000000000,"busy":false}}}
-> {"id":4,"method":"send_message","session_id":"s1","text":"hi"}
<- {"type":"response","id":4,"result":{}}
<- {"type":"event","session_id":"s1","seq":1,"event":{"type":"turn_started"}}
<- {"type":"event","session_id":"s1","seq":2,"event":{"type":"text_delta","text":"echo: "}}
<- {"type":"event","session_id":"s1","seq":3,"event":{"type":"text_delta","text":"hi"}}
<- {"type":"event","session_id":"s1","seq":4,"event":{"type":"turn_finished","outcome":"completed"}}
```

## Versioning

Version 1 is the first public version. Within a major version, the service may add
methods, event types, error codes and optional fields. Clients must ignore unknown
fields and event types. An incompatible change increments `PROTOCOL_VERSION`, and the
service will refuse versions it does not speak.
