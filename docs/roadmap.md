# Typic: the complete-experience roadmap

*Research and implementation plan — 5 December 2026*

## 0. The short version

Typic does not feel incomplete because its foundations are weak. It feels incomplete because
the agent currently has very little surface area to work with.

The service/client split, the sandbox, the network modes, the permission model, session
persistence, cancellation, the TUI, and the protocol are better than most terminal agents
start with. What is missing is the layer users actually touch every minute:

- the agent can read a file but cannot make a surgical edit;
- it cannot search a repository without asking to run `grep` through a shell;
- it does not know the project's `AGENTS.md`;
- it cannot show a plan or keep a todo list;
- `/model` throws away the conversation instead of switching models;
- undo takes back one file write, not a prompt or a turn;
- there are no checkpoints, no forks, no custom commands, no hooks, no subagents;
- there is no headless mode and no editor protocol;
- cost is visible only in the web UI, and there is no budget.

The fix is not to turn Typic into a monolith. Its architecture was built for optional,
lazily-loaded capabilities: unused tools cost nothing, sessions are independent, and every
client speaks one protocol. The job is to fill that architecture with the capabilities a
2026 coding agent is expected to have, while keeping the binary small and the idle footprint
near zero.

I propose four milestones:

| Milestone | Theme | What changes for the user |
|---|---|---|
| **0.2 — A real coding agent** | Capability | Edit, search, project rules, plan/todo, model switching, file mentions, review |
| **0.3 — Safe to explore** | Trust | Checkpoints, rewind, fork, permission modes, cost budgets, session lifecycle |
| **0.4 — Make it yours** | Extensibility | Custom commands, interoperable skills, hooks, subagents, project config, modern MCP |
| **1.0 — Everywhere** | Platform | Headless/CI, ACP for editors, schema/SDK, remote access, distribution and polish |

The first milestone is the one I would start immediately. It removes the daily friction that
makes Typic feel like a demo even when the model is good.

## Status — 6 December 2026

A large part of the first two milestones is now implemented and tested:

- **Editing and search:** `edit_file`, `apply_patch`, `grep`, `glob`, plus `.gitignore`
  handling, caps and diffs.
- **Project context:** `AGENTS.md` / `TYPIC.md` / `CLAUDE.md` discovery, global rules, a
  32 KiB cap and provenance.
- **Planning:** build / plan / review modes, `update_plan`, a visible checklist and Shift+Tab.
- **Sessions:** in-place `/model`, `/rename`, `/fork`, `/rewind` with file restoration,
  manual `/compact`, `/status`, `/context`, `/init`, `/diff` and `/review`.
- **Input:** `@file` picker, images and PDFs (core, OpenAI-compatible and Anthropic
  providers), `--attach` for headless runs, and server-side `@path` expansion; secret-file
  blocking.
- **Control:** ordered permission rules, read-only modes, per-chat cost caps, a private audit
  log, `/rules` and `/audit`.
- **Extensibility:** `.typic/commands` and `.agents` / `.claude` skill paths, a read-only
  research subagent, lifecycle hooks, persistent stdio MCP servers, HTTP MCP transport, and
  a safe project-config subset (`.typic/config.toml` can only tighten permissions/limits).
- **Platform:** `typic exec` with JSON output, `typic acp` for editors, `typic doctor`,
  HttpOnly-cookie web auth, focus-aware notifications, `$EDITOR` handoff, configurable keys,
  named colour themes, authenticated TCP transport, generated JSON Schema, Python/TypeScript
  clients, and cost display.
- **Recovery and tools:** redoable rewinds, background shell jobs, LSP diagnostics, and a
  dual-era MCP client (legacy plus the stateless 2026-07-28 `server/discover` path).

The only roadmap item intentionally left out is native macOS and Windows support. The
milestones below are kept as the design record; everything else in them is implemented.

---

## 1. How this was researched

This plan is based on four kinds of evidence:

1. **Source-code reading** of four mature open agents, cloned at the commit current on
   5 December 2026:
   - OpenCode (`sst/opencode`, TypeScript)
   - Charm Crush (`charmbracelet/crush`, Go)
   - Block Goose (`block/goose`, Rust)
   - OpenAI Codex (`openai/codex`, Rust)
2. **Official documentation** for Claude Code, Gemini CLI, Aider, Cline, and the protocols
   below.
3. **Hands-on inspection** of Typic's crates, protocol, TUI, web UI, provider layer, and
   configuration.
4. **Ecosystem specifications**: Agent Client Protocol (ACP), Model Context Protocol (MCP),
   `AGENTS.md`, and Agent Skills (`SKILL.md`).

The short version of the comparison:

| | Typic | OpenCode | Crush | Codex | Claude Code |
|---|---|---|---|---|---|
| Built-in tool breadth | 4 file/shell tools + skill loader | ~29 tool modules | ~30 distinct tools | ~20 native tools | ~20 tools |
| Surgical edit | No (whole-file write) | Yes | Yes | `apply_patch` | Yes |
| Search / glob | No (shell only) | Yes | Yes | Yes | Yes |
| Project rules | No | `AGENTS.md` / `CLAUDE.md` | `AGENTS.md` | `AGENTS.md` | `CLAUDE.md` / `AGENTS.md` |
| Plan mode / todo | No | Yes | Yes | Yes | Yes |
| Subagents | No | Yes | Yes | Yes | Yes |
| Checkpoints / rewind | One-file undo | Yes | Session revert | Fork / rewind | Yes |
| Mid-session model switch | No (restart) | Yes | Yes | Yes | Yes |
| Custom commands | No | Yes | Yes | Yes | Yes |
| Hooks | No | Plugins/hooks | Yes | Yes | Yes |
| MCP | stdio, tools only, per call | Full | stdio/HTTP/SSE | Full | Full |
| Headless / CI | No | Yes | Yes | `codex exec` | `-p` |
| Editor protocol | No | ACP/server | Server | App server / IDE | ACP/IDE extensions |
| Cost / budget | Web only | Yes | Yes | `/usage` | Yes |
| Windows | No | Yes | Yes | Yes | Yes |

Numbers are approximate and include test/helper files in some repositories; the point is the
order of magnitude, not an exact count. The gap is not one missing feature. It is a missing
layer of capability.

---

## 2. What is already good, and must stay good

Before listing gaps, it is worth being explicit about the things this roadmap must not break.
They are Typic's reason to exist.

- **A real service boundary.** The TUI, web UI, and any future client use the same protocol.
  Features are not bolted into the terminal.
- **A small, static binary.** The release binary is about 6.2 MB and starts in milliseconds.
- **Low idle cost.** No polling loop, no background indexer, no resident model process.
- **A strong local security model.** `bwrap` sandbox, workspace-only file access, hidden
  credential paths, three network modes, policy checks before approval.
- **Explicit permissions.** The runtime enforces capabilities; the model cannot grant itself
  anything.
- **Bounded everything.** Frame sizes, tool output, session lists, search, context, retries.
- **A readable, restrained TUI.** It does not compete with the work.
- **An open protocol.** Third-party clients can do what the official client does.

Every item below should be implemented as an optional module, lazily initialized, and
capability-gated. If a feature cannot fit that shape, it should not be in the core.

---

## 3. The diagnosis: why it feels incomplete

### 3.1 The agent cannot edit code the way modern models expect

Typic's file tools are `read_file`, `list_dir`, and `write_file`. `write_file` requires the
complete new contents of the file. That is fine for creating a file and terrible for changing
one line in a 2,000-line file:

- the model must reproduce the entire file, which is slow and token-expensive;
- a single transcription mistake corrupts unrelated code;
- the approval diff is huge, so the user stops reading it;
- models are trained on `str_replace`/`apply_patch`-style tools and use them better.

OpenCode, Crush, Codex, Claude Code, Cline, and Aider all have a surgical edit tool. This is
the single highest-impact missing capability.

### 3.2 The agent cannot search

There is no `grep` and no `glob`. The model can run `grep` through `exec`, but that means:

- an approval prompt for a read-only operation;
- a bubblewrap process for something that should be instant;
- output shaped for a human, not for a model;
- no `.gitignore` awareness, no result caps, no line context.

Search is how an agent builds a mental model of a repository. Without it, the model either
asks the user for files or reads too much.

### 3.3 The agent does not know the project

The system prompt says "you are Typic, working in this folder". It does not load
`AGENTS.md`, the convention used by more than 60,000 public repositories and supported by
Codex, OpenCode, Crush, Zed, Cursor, Copilot, Gemini CLI, goose, and others. It does not read
a global preference file. It does not load nested rules when the agent enters a subdirectory.

Every project therefore starts from zero. The model guesses the test command, the package
manager, the style, and the architecture.

### 3.4 There is no plan and no visible progress

Long tasks are a stream of tool calls. The user cannot see what the agent intends to do, what
it has finished, or what is left. There is no plan mode, no todo list, no "here is what I will
change before I change it".

Plan mode is not a luxury. It is how users avoid paying for the wrong implementation. Every
serious agent now has one.

### 3.5 The session fights the user

Three examples from the current code:

- **`/model` restarts the service and starts a new chat.** The comment in `app.rs` says it
  plainly: "`/model` has no requested start, so it begins a new chat." A user who wants a
  cheaper model for one question loses the context.
- **Undo is one file write at a time.** There is no "take me back to before that prompt",
  no restore of the conversation, no fork.
- **There is no rename, no archive, no retention policy.** Sessions accumulate as JSONL files
  forever.

Modern sessions are branchable, rewindable, and cheap to keep tidy. Typic sessions are
append-only logs with a single undo stack.

### 3.6 The agent cannot be extended by the user

Skills exist, but they are model-only: there is no `/skill-name`, no project command
directory, no hooks, no agent profiles. A user cannot package "review this diff", "write the
release notes", or "run our lint and fix it" as a repeatable command.

MCP exists, but only stdio, only tools, one process per call. The current protocol version is
`2024-11-05`; the ecosystem has moved through `2025-11-25` to `2026-07-28` with Streamable
HTTP, resources, prompts, elicitation, and OAuth. A tools-only, stdio-only client feels like a
2024 client.

### 3.7 The agent cannot be automated

There is no `typic run "..."`, no JSON output, no exit-code contract, no way to use Typic from
a script, a CI job, a Git hook, or another program except by writing a protocol client. The
TUI refuses to start without a terminal.

For a project whose thesis is "an independent service controlled by any client", this is the
biggest strategic gap. The service is independent; the ways to drive it are not.

### 3.8 The product is missing its finishing layer

No `doctor`, no update check, no installer, no license, no release artifacts, no completion
scripts, no notifications when a long turn finishes, no theme or keybind configuration, no
cost budget, no retention. None of these is hard. Together they are the difference between
"a project" and "a tool I use every day".

---

## 4. Design principles for the work

These are the rules I will hold myself to while implementing the roadmap.

1. **Capability, not weight.** A new tool is registered only when enabled. An unused MCP
   server is never started. An unused command file is never read.
2. **One protocol.** Every feature must be usable by a third-party client through the public
   protocol. No TUI-only features, no web-only shortcuts.
3. **Additive compatibility.** Protocol v1 clients keep working. New methods, events, and
   optional fields are added; breaking changes wait for a documented v2.
4. **Human control at the boundary.** The model may propose; the runtime authorizes. New
   capabilities inherit the permission and sandbox model.
5. **No silent surprises.** Model switches, compaction, checkpoint restores, and hook
   decisions are visible in the transcript and in events.
6. **Measured, not guessed.** Every performance claim gets a benchmark; every agent feature
   gets an evaluation task.
7. **Restraint in the interface.** No decorative panels. A plan is shown because it changes
   what the user does, not because it looks busy.

### 4.1 Session state: an append-only log plus a small sidecar

Typic's JSONL log is a good source of truth for messages. It is a poor place to put mutable
state (title, mode, plan, usage, fork point, rewind staging). Rewriting the log for every
rename or plan update is expensive and risks corruption.

Keep the log append-only and add a sidecar:

```
<data>/sessions/<id>.jsonl           # meta line + messages (unchanged)
<data>/sessions/<id>.state.json      # mutable session state, atomic replace
<data>/sessions/<id>/checkpoints/    # content-addressed file snapshots
```

`SessionState` (all fields `#[serde(default)]`) carries: `updated_ms`, `title` and
`title_source`, `archived`, `mode`, `agent`, `fork` point, `summary` and the seq it covers,
`usage` totals and `cost_usd`, `todos`, `view_end_seq` (rewind visibility), and staged
`revert` data. A missing sidecar means an old session; defaults make migration automatic.

This one decision makes rename, plan/todo, model switching, fork, rewind, and usage reporting
cheap, and it keeps the message log crash-safe.

### 4.2 Protocol: additive requests and events

Keep protocol v1 working. Add optional fields and new methods; reserve a v2 for the remote
transport or a genuinely breaking session change.

New requests: `rename_session`, `set_session_model`, `set_session_mode`, `fork_session`,
`rewind_session`, `commit_rewind`, `cancel_rewind`, `compact_session`, `export_session`,
`get_session_state`, `list_commands`, `list_skills`, `mcp_status`, and `set_permission_rules`.

New events: `session_renamed`, `session_archived`, `session_forked`, `plan_updated`,
`compaction_started`, `compaction_finished`, `model_changed`, `revert_staged`,
`revert_committed`, `revert_cleared`, `usage_updated`, and `notice`.

`SessionInfo` gains optional `mode`, `agent`, `parent_id`, `context_used`, `cost_usd`, and
`archived`. Everything is optional and ignored by old clients. The wire types are the source
of truth; a JSON Schema and SDKs come later.

### 4.3 Runtime hooks for plans, checkpoints, and subagents

The `Host` trait is the seam. Extend it with:

- `update_plan(&self, steps)` — persist and emit a `plan_updated` event.
- `checkpoint(&self, change)` — record a file before/after hash for the current turn.
- `spawn_agent(&self, request)` — run a child session, with a depth/concurrency limit.
- `usage(&self, stats)` — accumulate tokens and cost.

Keep these synchronous initially. A subagent that runs in the same thread is enough for a
first version; parallel children can come after the protocol and cancellation story is solid.

### 4.4 Tool registry and capability metadata

The existing `Tool` trait is a good foundation. Add:

- a `parallel_safe` flag, so independent reads can run concurrently later;
- a stable `ToolKind`/capability for UI grouping;
- per-session filtering (plan mode, subagent allowlists);
- a short model-facing description plus the JSON schema, with a size budget;
- a `ToolOutput` that can carry a diff or a file-change summary, not only text.

This keeps new tools optional and cheap, which is the whole point of Typic's design.

---

## 5. Milestone 0.2 — "A real coding agent"

**Goal:** the model can see, change, and verify code the way it expects to; the session stops
fighting the user.

This is the milestone I would start now. It is mostly independent work that can land in small
PRs, and each item is immediately visible.

### 5.1 Surgical editing: `edit_file` and `apply_patch`

**What the user gets**

- The agent changes the exact lines it means to change.
- The approval preview is a small, readable diff, not a whole-file replacement.
- Multi-file changes arrive as one reviewable patch.

**Implementation**

- Add `edit_file` to `typic-core/src/tools/fs.rs`:
  - `path`, `old_string`, `new_string`, `replace_all?`;
  - fail if `old_string` is absent or ambiguous (unless `replace_all`);
  - return the changed line range and a short diff;
  - reuse the existing atomic write and undo log;
  - capability `fs_write`, same approval flow, diff preview.
- Add `apply_patch` for multi-file unified diffs:
  - parse the common `*** Begin Patch` / `*** Update File` format;
  - validate every path inside the workspace before writing anything;
  - apply atomically per file, record all files in one undo checkpoint;
  - cap patch size and file count.
- Keep `write_file` for new files and deliberate rewrites.

**Acceptance**

- A one-line change in a 2,000-line file produces a diff of one line.
- An ambiguous `old_string` fails with a useful message.
- A patch that touches a path outside the workspace is rejected before any write.
- Undo restores every file in a multi-file patch.

**Effort:** S/M.

### 5.2 Search: `grep` and `glob`

**What the user gets**

- "Where is this symbol used?" is answered in one step, without a shell approval.
- Respect for `.gitignore`, binary files, and result limits.
- Results include path, line number, and a little context.

**Implementation**

- Add `grep`:
  - pattern (literal or regex), optional path/glob filter, case sensitivity, context lines;
  - walk with the `ignore` crate (or a small internal walker) so `.gitignore` and hidden
    directories behave;
  - cap files scanned, matches returned, and bytes per match;
  - capability `fs_read`.
- Add `glob`:
  - pattern such as `**/*.rs`, optional root;
  - sorted, capped, directories marked;
  - capability `fs_read`.
- Add a native `list_dir` recursion option rather than a second listing tool.
- Do not add a separate `find` tool; `glob` covers it.

**Acceptance**

- Searching a large repository returns within the tool timeout and never reads outside the
  workspace.
- `.gitignore` entries are skipped by default (with an option to include them).
- Results are stable and capped, with a clear "more results" marker.

**Effort:** S/M.

### 5.3 Project instructions: `AGENTS.md`, `TYPIC.md`, global rules

**What the user gets**

- Typic knows the build command, test command, style, and architecture of the project.
- A global preference file applies everywhere.
- `/init` writes a starting `AGENTS.md` by inspecting the repository.
- `/context` shows exactly which instruction files are loaded and how many bytes they use.

**Implementation**

- Add `typic-core/src/instructions.rs`:
  - global: `$TYPIC_CONFIG_DIR/AGENTS.md`, with an `AGENTS.override.md` preference;
  - project: from the Git root (or workspace root) down to the workspace, checking
    `AGENTS.override.md`, then `AGENTS.md`, then `TYPIC.md`, then `CLAUDE.md` as fallback;
  - nested: load a subdirectory's file the first time a read or edit enters it;
  - cap the combined text at 32 KiB (configurable), skip empty files, record provenance;
  - never follow `@path` imports outside the workspace without approval.
- Inject the result as a distinct "Project instructions" block in the system prompt, not as
  user content. Instructions are context, not policy.
- Cache by path + mtime, so a turn does not rescan the tree on every model call.
- Add `/init`: inspect manifests, CI, Makefile/justfile, test directories; propose a concise
  `AGENTS.md`; write it only after approval.
- Add `/context`: list loaded files, sizes, skills, and the current context budget.

**Acceptance**

- A repository with `AGENTS.md` at the root has it in the first model call.
- A nested `AGENTS.md` loads when the agent reads a file in that directory, once.
- The total never exceeds the cap; `/context` explains any truncation.
- A cloned repository cannot cause a file outside the workspace to be read through an import.

**Effort:** S/M.

### 5.4 Plan mode and a visible todo list

**What the user gets**

- A read-only mode for thinking before touching code.
- A checklist the agent maintains as it works.
- A clear "here is the plan, shall I build it?" moment.

**Implementation**

- Add a session `mode`: `build`, `plan`, `review` (later: custom modes).
- `plan` hides write/exec tools at the registry level, adds planning instructions, and allows
  `update_plan`.
- Add an `update_plan` tool:
  - steps with `pending` / `in_progress` / `completed`;
  - at most one `in_progress`;
  - persisted with the session;
  - emitted as a `plan_updated` event.
- TUI: a compact checklist above the composer, foldable; Shift+Tab cycles modes; `/plan`.
- When a plan is ready, offer "start building" which switches to `build` and sends the plan
  as the next instruction.
- In `review` mode, only read tools and `exec` (for tests) are available; the agent reports
  findings and cannot edit.

**Acceptance**

- Plan mode cannot write a file or run a command even if the model asks.
- A resumed session restores its plan and mode.
- A completed plan collapses to a one-line summary; an in-progress plan stays visible.

**Effort:** M.

### 5.5 Session flow: model switching, rename, compact, continue

**What the user gets**

- `/model` changes the model in the current chat. The conversation stays.
- `/rename` gives a chat a name that sticks.
- `/compact` compacts now; `/continue` resumes after a max-iteration stop.
- `/status` shows model, mode, workspace, context, cost, and limits.

**Implementation**

- Make provider/model mutable on `SessionMeta`.
- Add `set_session_model`, `rename_session`, `compact_session`, `continue_turn` requests.
- Snapshot the new model's context window and output limit at switch time; keep the same
  history; warn if the new model's window is smaller than the current context.
- `/model` opens a picker, then applies to the live session; no service restart.
- `compact_session` runs the existing summarizer with a visible marker and pinned content.
- `continue_turn` sends a synthetic "continue from where you stopped" instruction, or better,
  re-enters the loop with the current history.
- `/rename` updates the title (the existing `set_title` path).

**Acceptance**

- Switching from a 200k model to a 32k model either compacts first or warns and offers to.
- A rename survives a service restart.
- Compaction never drops project instructions, the current plan, or loaded skill bodies.

**Effort:** M.

### 5.6 Input parity: `@file`, images, shell passthrough

**What the user gets**

- Type `@` and pick a file with fuzzy search; its contents are attached to the message.
- Paste or attach an image/PDF for models that accept it.
- Prefix a line with `!` to run a shell command yourself, with output added to the chat.

**Implementation**

- `@` picker in the TUI, backed by the same `glob` walker; insert a stable path reference,
  optionally with a line range (`@src/main.rs#10-40`).
- Protocol: `send_message` gains optional `attachments: [{path, kind, range?}]`.
- Service expands attachments inside the workspace, with size/type caps, into provider-native
  content blocks (text now, image when the model supports it).
- Provider layer: `Message::User` gains a content-parts representation; OpenAI-compatible
  `image_url`, Anthropic `image` blocks; capability check before sending.
- `!command` runs through the normal `exec` path, but with the user's explicit intent and a
  visible result; it does not ask the model.
- Web: file drop and paste upload to the local service.

**Acceptance**

- An attached file is not re-read through a tool call.
- An image sent to a text-only model produces a clear error before the request.
- `!` output is bounded and cannot be mistaken for model output.

**Effort:** M (images), S (`@` and `!`).

### 5.7 Context correctness and visible compaction

**What the user gets**

- Typic uses the model's actual context window, not a fixed 512 KiB.
- The header and `/stats` show how close the next request is to the limit, including cache
  reads/writes when the provider reports them.
- Compaction is a visible event with a summary the user can inspect.
- A provider "context too long" error does not end the turn; Typic shrinks and retries.

**Implementation**

- Add a token ledger per session: input, output, reasoning, cache read, cache write, and
  estimated vs provider-reported. Use it for the budget and for cost.
- Derive the per-turn budget from `context_window` minus a reserve for output and tools;
  fall back to `context_budget_bytes` only when the window is unknown.
- Trigger compaction at a window-aware threshold (about 75–90%), not at a byte count. Keep a
  recent verbatim tail; summarize the older part with a structured prompt (objective,
  requirements, decisions, completed/active/blocked, next step, files, context).
- Pin project instructions, the active plan, loaded skill bodies, and the current todo list
  across compaction. Re-inject them after the summary.
- Keep message ordering stable so prompt caching works; avoid rewriting the prefix on every
  turn. Report cache hits when the provider exposes them.
- On a context-length rejection, retry once with a smaller tail (85%, 70%, 50%) before
  failing; emit a visible notice.
- Add `/compact [focus]` and a "compact from here" action later.
- Add `/context` as a context coach: a breakdown of what is filling the window (rules,
  skills, plan, tools, recent turns, summary), with actions to pin, drop, or compact a
  section.
- Emit `compaction_started` / `compaction_finished` with before/after token counts.

**Acceptance**

- A 32k-token model never receives more than its budget.
- A 1M-token model is not artificially limited to 512 KiB.
- After compaction, the next request includes the summary, the plan, project rules, and
  loaded skills.
- A simulated context-overflow response is recovered without losing the turn.

**Effort:** M, but high impact.

### 5.8 Review workflow: `/diff`, `/review`, `/commit`

**What the user gets**

- See everything the agent changed since the last checkpoint.
- Ask for a review of the current diff, with findings ordered by severity.
- Generate a commit message and commit with approval.

**Implementation**

- `/diff` reads `git diff` plus Typic's own file-change records; if not a Git repo, use the
  checkpoint/undo records. The viewer supports unified/split modes, per-file and per-hunk
  navigation, and a "reviewed" mark per file.
- `/review` sends the diff to a review prompt with read-only tools; findings cite file/line.
- `/commit` stages only files the agent changed (with confirmation), generates a message in
  the project's style, and runs `git commit` through the `exec` approval path.
- Put the current branch, dirty state, and recent commits in the system context (cheap, high
  signal).

**Acceptance**

- `/diff` shows both tracked and untracked changes.
- `/review` cannot edit files.
- `/commit` never commits files the user did not approve.

**Effort:** S/M.

### 5.9 Sensitive files and redaction

**What the user gets**

- Typic does not read `.env`, private keys, or credential files inside the project unless the
  user explicitly allows it.
- Exports and diagnostics redact likely secrets.
- A project can add its own exclusions with `.typicignore`.

**Implementation**

- Extend the hidden-path check with a default-deny list for `.env*`, `*.pem`, `*.key`,
  `id_rsa*`, `id_ed25519*`, `.ssh/**`, `.aws/**`, `.config/gcloud/**`, `credentials*`,
  `.npmrc`, and `.pypirc`.
- A blocked read is a normal tool error with a one-time override path that requires explicit
  confirmation, not a silent skip.
- Add `.typicignore` using gitignore syntax, checked in the same place as `.gitignore`.
- Add a redactor for provider-key prefixes, bearer tokens, private-key blocks, and values of
  environment variables named `*_KEY`, `*_TOKEN`, `*_SECRET`.
- Use the redactor in `/export`, `typic export --sanitize`, `typic doctor`, and any
  diagnostics bundle. Show a preview of what will be redacted.

**Acceptance**

- `read_file(".env")` is refused by default.
- A test proves that a fake `sk-...` value is redacted from an export.
- An explicit override is auditable and scoped to one read.

**Effort:** S/M.

### 5.10 First-run polish: starter prompts, a demo path, a model probe

**What the user gets**

- The empty state suggests three things that work in *this* repository.
- A first-time user can try Typic without a key (`demo` provider) before choosing a provider.
- Setup verifies that the chosen model actually streams and accepts tool calls, instead of
  failing on the first real prompt.

**Implementation**

- Detect project type from manifests and CI; offer "Explain this codebase", "Run the tests and
  fix the first failure", and "Review my uncommitted changes".
- Show the demo provider on the first-run page when no key is found; make the limitation
  explicit.
- After setup, send a tiny tool-calling probe with a 10-second timeout; report success or a
  concrete failure, and let the user continue anyway.
- Add a one-line "what's new" note after an update (read from a bundled changelog).

**Acceptance**

- A fresh install with no keys can reach a useful demo turn.
- A model that cannot call tools is flagged before the first real task.
- Starter prompts reference only files that exist.

**Effort:** S.

### 5.11 Cost and usage awareness

**What the user gets**

- A running cost for the chat, not just tokens.
- A warning before a configured budget is exceeded.
- A `/usage` breakdown by model call.

**Implementation**

- Persist `input_price` and `output_price` in the provider config when setup chooses a model
  (the catalogue already has them).
- Compute cost from the `ModelStats` already stored on each assistant message; no new
  storage format.
- Add session totals to `SessionInfo` or a `usage` request.
- TUI `/stats` and header show cost when known; web already does.
- Add `max_cost_usd` per session/day; emit `budget_warning` at 80%, ask or stop at 100%.
- Label estimated token counts, never present them as exact.

**Acceptance**

- A chat with known prices shows a stable total across restarts.
- An unknown price shows "unknown", not zero.
- The budget check runs before a model call, not after the overspend.

**Effort:** S.

---

## 6. Milestone 0.3 — "Safe to explore"

**Goal:** the user can let the agent run faster because mistakes are cheap and reversible.

### 6.1 Checkpoints and rewind

- Create a checkpoint at every user prompt. Key it to the first message seq of the turn.
- Before each file mutation, record `(path, before_hash)`; after success, `(path, after_hash)`.
  Store contents as content-addressed blobs under the session's checkpoint directory; use
  hard links or reflinks where the filesystem supports them.
- `/rewind` opens a list of prompts; choose:
  - restore code and conversation;
  - restore conversation only;
  - restore code only;
  - summarize from here.
- Stage the file restore first, show the changed files and a diff, then commit or cancel. Do
  not delete messages until the user commits; keep a `view_end_seq` boundary so redo works.
- Persist checkpoints with the session; retain the last N (configurable, default 100) and a
  disk budget; delete blobs no checkpoint references.
- Command-made changes are not snapshotted in the first version; document that limitation and
  make it visible in the rewind sheet. A later version can snapshot the workspace before
  mutating commands.
- On resume, a checkpoint whose blobs are missing is shown as unavailable, not as success.

**Effort:** M/L; conversation-only rewind can ship first.

### 6.2 Fork and worktree

- Fork a session from any completed turn boundary: copy the prefix into a new session, keep
  the same workspace, optionally create a Git worktree for isolated parallel work.
- `fork_session { session_id, at_message?, title?, worktree? }`.
- Validate that the boundary is a user message or round it down to one, so a fork never
  starts with orphaned tool calls.
- TUI `/fork`; session picker shows parent/child. The child stores its parent and boundary.
- Worktree creation uses `git worktree add` through the normal command policy; the new
  session's workspace is the worktree.
- A forked conversation does not revert files; the user chooses whether to start clean.
- For provider cache affinity, use the parent id for the child's first turn, then the child
  id (optional optimization).

**Effort:** M/L.

### 6.3 Permission modes and rules

- Session modes: `plan` (read-only), `ask` (current), `accept-edits` (writes allowed, commands
  ask), `yolo` (all allowed), with a visible amber/red indicator.
- Ordered rules: `{ action, resource, effect }`, last match wins, glob paths and command
  prefixes. A rule can be scoped once / session / project / global.
- The runtime enforces the rules; a UI mode is a preset over the same engine, not a separate
  security path.
- Project rules can tighten but not silently loosen the user's global policy.
- `Shift+Tab` cycles safe modes; `yolo` requires an explicit confirmation.

**Effort:** M.

### 6.4 Session lifecycle

- Rename, archive, restore, export all, delete with confirmation.
- Optional generated titles: a cheap model names the chat after the first assistant reply; a
  manual rename always wins. The first-line fallback stays.
- Export a session as Markdown, JSON, or self-contained HTML; sanitize with the redactor.
  Do not build a hosted share service; a local file is the privacy-preserving answer.
- Edit the last user message and resend; on rewind, restore the original prompt into the
  composer.
- Preview the last user and assistant line in the picker; show busy and attached-client
  indicators.
- Retention policy: keep last N sessions or N days, configurable; never delete a session with
  an active descendant.
- Compact the JSONL log (drop duplicate summaries, rewrite atomically) on demand.
- Repair a half-finished turn on load: if the last assistant message has tool calls without
  results, append synthetic "interrupted" results so the next provider request is valid.
- Search stays bounded but is not silently truncated to a 30-day window; document the limit.

**Effort:** M.

### 6.5 Web UI hardening and parity

- Bootstrap the token in the URL once, exchange it for an HttpOnly, SameSite=Strict cookie,
  redirect to a clean URL, reject query tokens afterwards.
- Add CSP, Origin checks, and CSRF protection for state-changing requests.
- Bring the web UI to parity: model switch, plan/todo, diff/rewind, attachments, mode.
- Keep the local-only default; document SSH forwarding.

**Effort:** S/M.

### 6.6 Notifications, editor handoff, and terminal title

- Notify when a turn finishes or an approval is waiting, but only when the terminal is
  unfocused. Backends: bell, OSC 9/777/99, native where available; configurable.
- Set the terminal title to the session and current state (`running`, `needs approval`,
  `done`).
- `Ctrl+G` opens the current prompt in `$EDITOR`; save and return inserts it.
- Add a notification when a long command finishes in the background.
- Queue vs steer: Enter during a turn queues (current behavior); an explicit "steer" action
  delivers the message at the next model step without cancelling the turn. Queued messages
  can be edited or deleted before they are sent.
- `/btw`: ask a side question without adding it to the main conversation context; the answer
  appears in a dismissible panel.

**Effort:** S.

### 6.7 Scoped approvals, `/rules`, and an audit trail

- Replace capability-level "always" with rules: `tool` + optional pattern + scope (`once`,
  `session`, `project`, `global`).
- Show the exact rule an "always" answer will create, and let the user edit it before
  accepting.
- Keep the conversation readable while asking; dock the question above the composer rather
  than covering the transcript.
- Add `GET /audit` / `typic audit <id>`: timestamp, tool, capability, rule, decision,
  command, exit code, files touched, duration, network hosts.
- `/rules` lists active rules with one-key revoke.
- Risk-explained approvals: show the parsed command, the files/network it can reach, whether
  it is reversible, and what data leaves the machine.
- Learnable rules: after the same approval three times, offer to turn it into a scoped rule
  ("You have approved `cargo test` 3 times. Always allow it in this project?").
- Project rules may tighten the user's global policy, never silently loosen it.

**Effort:** M.

### 6.8 Failure recovery: fallback, retry, offline

- Visible retry state: "attempt 2 of 3, retrying in 4s", with a cancel action.
- Per-session fallback chain: if the primary provider fails before any text is emitted, try
  the next configured model; show a notice and keep the same session.
- Offline/provider-outage banner with "retry last turn" (the prompt is preserved).
- Distinguish auth, rate-limit, context-overflow, network, and malformed-response failures,
  each with a concrete next action.
- A failed turn leaves the session usable; the user can edit and resend the last prompt.

**Effort:** M.

### 6.9 Multi-client attach and observer mode

- `typic attach <id>`: open a second TUI against a session already running elsewhere.
- Observer mode: read-only follow of a live session (useful over SSH or on a second screen).
- Show attached clients and who is allowed to answer a permission question; never let an
  observer approve.
- The protocol already supports multiple subscribers; this is mostly client state, a
  presence event, and a permission-ownership rule.

**Effort:** S/M.

---

## 7. Milestone 0.4 — "Make it yours"

**Goal:** users can package their workflow, and the ecosystem's files work in Typic.

### 7.1 Commands and interoperable skills

- Discover skills in `.agents/skills`, `.claude/skills`, `.typic/skills`, ancestors, and user
  scope; project overrides user.
- Require spec-compliant `name` and `description`; parse `license`, `compatibility`,
  `metadata`, and `allowed-tools` (without granting permissions silently).
- On load, return the body, the skill directory, and a list of `scripts/`, `references/`,
  `assets/` files; do not eagerly read them.
- Add `/skill-name` and a command palette entry for every user-invocable skill.
- Add `.typic/commands/*.md` with `$ARGUMENTS`, `$1`, optional frontmatter (`description`,
  `agent`, `model`, `subagent`).
- Expose the command list over the protocol and ACP `available_commands_update`.
- Protect loaded skill bodies and project rules from compaction.

**Effort:** M.

### 7.2 Hooks

- Implement a compatible subset: `SessionStart`, `UserPromptSubmit`, `PreToolUse`,
  `PostToolUse`, `Stop`, `SessionEnd`, `PreCompact`, `PostCompact`.
- Command hooks only initially: JSON on stdin, JSON/exit code on stdout, timeout, bounded
  output.
- `PreToolUse` can allow/ask/deny and rewrite input; `PostToolUse` can add feedback.
- Load from `.typic/hooks.json` and the user config; optionally read `.claude/settings.json`
  and `.codex/hooks.json`.
- Require explicit trust for project hooks, pinned to a hash of the definition. A cloned
  repository must not execute hooks silently.
- Run hooks with the same sandbox/permission model as commands, not with silent full access.

**Effort:** M.

### 7.3 Subagents and agent profiles

- Add a `task` tool: `description`, `prompt`, `agent?`, `model?`.
- Each child runs in its own session with a fresh context, an explicit tool allowlist, and
  the parent's permission policy (or stricter).
- Return a summary and a reference to the child transcript, not the child's full context.
- Limit depth (1–2) and concurrency; make parallel calls explicit.
- Add `.typic/agents/*.md` with `description`, `tools`, `model`, `mode`, and a system prompt.
- Allow per-role models: a cheap model for titles, summaries, and read-only exploration; the
  session model for implementation.
- TUI shows child sessions nested under the parent; `/agents` lists them.
- ACP exposes children as subagent sessions when the client supports it.

**Effort:** L.

### 7.4 Project-scoped configuration

- Load `.typic/config.toml` from the workspace, with global < project precedence.
- Allow tools, permissions, model defaults, MCP servers, commands, hooks, and agents.
- Secrets stay in the global key store; project config may reference a key by name, never
  contain one.
- On first use of a project config that can execute code (MCP, hooks), show the exact
  commands and require trust.
- `typic config` / `/config` shows the effective merged configuration and where each value
  came from.

**Effort:** M.

### 7.5 MCP modernization

- Dual-era client: keep `2024-11-05` compatibility, add `2026-07-28` stateless requests,
  `server/discover`, and `resultType`.
- Transports: stdio and Streamable HTTP; persistent stdio servers with lazy start and idle
  shutdown; subscriptions where supported.
- Resources and prompts: expose resources as `@` candidates, prompts as commands.
- Elicitation: form/URL dialogs for servers that ask for input.
- Sandbox local stdio servers where feasible; require explicit consent for exact commands;
  never pass provider keys unless `pass_env` names them.
- OAuth 2.1 for remote servers, with PKCE and OS keychain storage, after the transport works.

This is the largest single work item in the roadmap. It should not block 0.2/0.3.

**Effort:** L.

### 7.6 Managers, background jobs, and optional tools

- `/mcp`: list servers, transport, status, tool count, last error; enable/disable/restart;
  show the exact command before first trust.
- `/skills`: list installed skills, source, description, invocation name; enable/disable;
  open the skill folder.
- Background shell jobs: start a command, keep working, get a completion event, read output
  later, kill it. Bounded per session and cleaned up on exit.
- Optional `webfetch` tool (read a URL as markdown, with a size cap and network policy), and
  an optional `websearch` tool when a provider/API key is configured.
- Optional LSP client: start a language server from project config, expose diagnostics and
  definitions as tools. This is a differentiator, not table stakes; keep it off by default.

**Effort:** M (managers and jobs), M/L (web tools and LSP).

### 7.7 Model capabilities and reasoning effort

- Extend model metadata beyond context/output: tool calls, vision, reasoning, structured
  output, temperature, input modalities, and price. Take it from models.dev when known; never
  guess.
- Add request options to `CompletionRequest`: `temperature`, `reasoning_effort`,
  `max_output_tokens`, `tool_choice`, and `response_format`; map them per provider and omit
  unsupported ones.
- Support model variants such as `provider/model#high` for reasoning effort, with a picker
  in setup and `/model`.
- Add an optional Responses/Open Responses provider later; Chat Completions remains the
  compatibility base.
- Validate tool capability before a session starts; warn when a model cannot call tools.

**Effort:** M.

### 7.8 Summary of the 0.4 outcome

By the end of 0.4, a user can define a project's rules, commands, agents, hooks, and MCP
servers in the repository; choose a model per role; run subagents; and have all of it work
from the TUI, the web UI, or any future client. The binary is still small and nothing above
runs unless it is used.


---

## 8. Milestone 1.0 — "Everywhere"

**Goal:** Typic is a platform, not only a terminal application.

### 8.1 Headless and CI: `typic exec`

- `typic exec "prompt"` (alias `-p`), no TTY required.
- `--output-format text|json|stream-json`; `--json-schema` for structured output.
- `--session`, `--resume`, `--continue`, `--workspace`, `--provider`, `--model`.
- `--allowed-tools`, `--permission-mode`, `--max-turns`, `--max-budget-usd`.
- Stable exit codes: 0 success, 2 usage error, 3 provider/turn failure, 4 permission denied.
- stdin as context (`cat log | typic exec "explain this"`).
- JSON result includes session id, outcome, text, usage, cost, tool calls, and errors.
- A GitHub Action that installs the binary and runs a prompt; a generic action first, a
  mention-driven one later.

**Effort:** M.

### 8.2 ACP v1 adapter

- `typic acp`: a thin stdio JSON-RPC adapter that connects to the Typic service.
- `initialize`, `session/new`, `session/prompt`, `session/cancel`, `session/update`.
- `session/request_permission` mapped to Typic approvals; `allow_always` maps to folder
  remember.
- `session/load` replays history; `session/set_mode` maps to plan/build/review.
- Advertise `available_commands_update` for built-in and user commands.
- Support `resource_link` prompt blocks (read the file inside the workspace).
- Publish in the ACP registry after auth is defined.
- Keep the translation in its own crate; do not distort the service protocol.

This unlocks Zed, JetBrains, VS Code ACP clients, Neovim, Emacs, marimo, and Obsidian with one
adapter. It is the highest-leverage integration after `AGENTS.md`.

**Effort:** M.

### 8.3 Protocol schema and SDKs

- Generate a JSON Schema from the Rust wire types; publish it with the protocol version.
- Add a conformance test suite any client can run.
- Provide TypeScript and Python clients generated from the schema; keep the Rust client as the
  reference.
- Version the protocol and document compatibility rules.

**Effort:** M.

### 8.4 Remote access

- Add an authenticated transport (`ws://127.0.0.1:PORT` first) with a bearer token file,
  Origin checks, bounded queues, and TLS guidance.
- Scope sessions, history, subscriptions, and permission replies to the authenticated
  principal.
- Or document an SSH tunnel as the supported remote pattern and keep the Unix socket as the
  only transport. Decide before building.
- Audit every remote approval; never let one client answer another client's permission.

**Effort:** L.

### 8.5 Distribution and polish

- Choose a license (MIT or Apache-2.0) and add SPDX headers.
- Static binaries for Linux x86_64/aarch64, macOS, Windows; checksums; install script;
  Homebrew; Docker.
- `typic doctor`: config parse, key validity, provider reachability, bwrap, MCP servers, disk,
  version.
- Update check (opt-in, no telemetry) and release channel.
- Notifications on turn completion: bell, OSC 9/777/99, native where available; only when the
  terminal is unfocused.
- Theme file and configurable keybindings.
- A fixed status line with configurable fields: model, mode, context, cost, git branch,
  background jobs, and session state. Declarative fields, not a shell command run on every
  render.
- Shell completions and a man page.
- Docs as a product surface: `typic help <command>` for every command, an error-code index,
  an `llms.txt`, and a troubleshooting page that matches the wording of the errors.
- macOS sandbox (Seatbelt) and Windows support; if not now, say so clearly.
- Docs site with quickstart, configuration, protocol, recipes, and a security policy.

**Effort:** M/L.

### 8.6 Accessibility, release notes, and diagnostics

- A linear screen-reader mode: no mouse-only controls, stable reading order, plain-text
  descriptions of diffs and plans.
- Respect reduced motion; keep every animation optional.
- Correct Unicode width for CJK, emoji, and combining marks in the TUI.
- `typic diagnostics`: a redacted bundle with version, config shape (no secrets), provider
  reachability, sandbox status, recent errors, and session metadata.
- A privacy view: exactly which files, commands, hosts, and bytes left the machine for this
  session, with timestamps.
- A short "what changed" after each update, with a link to full release notes.
- `typic version --json` and a visible version in `/status`.

**Effort:** M.

---

## 9. What I would implement first

If we start now, the first two weeks should produce a version that already feels different.

**Week 1**

1. `edit_file` + `apply_patch`, with diff previews and multi-file undo.
2. `grep` + `glob`, with `.gitignore` handling and caps.
3. `AGENTS.md` discovery, global rules, `/init`, `/context`.
4. Secret-file deny list and export redaction.
5. Context budget derived from the model window.
6. Tests for all of the above, including path escapes and huge files.

**Week 2**

7. Plan mode + `update_plan` + checklist UI + Shift+Tab.
8. Mid-session `/model` (no restart, no new chat).
9. `@file` picker and shell `!` passthrough.
10. `/diff`, `/review`, `/compact`, `/status`, `/rename`.
11. Cost calculation from stored prices and `/stats` display.
12. Notifications, terminal title, and `$EDITOR` handoff.

**Week 3 (if the first two land cleanly)**

13. Checkpoints and `/rewind`.
14. Permission modes and rule-based approvals.
15. Session repair for interrupted turns.

This order is deliberate: items 1–6 make the agent materially more capable and close a real
security hole; items 7–12 make the experience legible; items 13–15 make it safe to let the
agent run.

---

## 10. What I will not build (at least not now)

The fastest way to ruin a lightweight harness is to copy every feature of every competitor.
These are explicit non-goals until the core experience is complete:

- **A desktop GUI or Electron app.** The TUI and web UI cover the need; ACP brings editors.
- **A plugin marketplace.** Support reading existing skill/command formats; do not run a
  marketplace.
- **Agent swarms or "teams" by default.** Subagents, yes; autonomous multi-agent debate, no.
- **A2A.** It solves agent-to-agent delegation, not editor-to-agent or agent-to-tool. Typic
  has no orchestration layer to justify it.
- **A built-in browser or computer-use stack.** MCP can provide it; do not grow the binary.
- **Cloud accounts, sync, or telemetry.** Local-first is the product.
- **A repo-wide embedding index.** `grep`/`glob` plus a good context budget is enough for the
  target hardware; revisit only with measurements.
- **An LSP server.** Typic is an agent, not a language tool. An LSP *client* for diagnostics
  is a possible later differentiator.
- **MCP Apps, MCP Tasks, sampling/roots/logging.** Early or deprecated; skip.

---

## 11. Success metrics and guardrails

These are the numbers I will use to decide whether the experience actually improved. They are
targets to calibrate, not marketing promises; measurement stays local and opt-in.

| Metric | Target |
|---|---|
| Install → first successful file edit | < 3 minutes, p50 |
| First-turn success on starter prompts | > 80% |
| Approvals per turn after ten turns | < 1.5 |
| Rewind success rate | > 99% |
| Sessions resumed after 24 hours | > 40% |
| Errors recovered without a new session | > 70% |
| Budget-cap breaches | 0 |
| Crash-free sessions | > 99.5% |
| TUI cold start | < 150 ms, p95 |
| Idle RSS | < 25 MB |
| Release binary | < 10 MB |

These are the properties I will defend while adding features:

- **Binary:** stay under 12 MB stripped.
- **Startup:** under 50 ms to first paint on a warm cache.
- **Idle:** under 25 MB RSS for the service with one open session; no polling when idle.
- **No new always-on process.** MCP servers, language servers, and hooks start lazily and stop
  when idle.
- **Every tool is optional.** Disabling a tool removes its schema and its cost.
- **Every feature has a test.** Path escapes, cancellation, permission denial, oversized
  output, and provider failure are part of the test matrix.
- **Every release has a benchmark.** Startup, idle RSS, binary size, and a small agent task
  suite (edit a file, fix a failing test, review a diff) run on a constrained machine.
- **No silent data loss.** Undo/checkpoint/compaction/rewind paths are crash-safe and tested.
- **No undocumented protocol changes.** The schema and changelog move with the code.

---

## 12. Decisions to make before implementation

A few choices change the shape of the work. My recommendations are in parentheses.

1. **Protocol compatibility.** Additive v1 changes, with a v2 only for the remote transport
   and breaking session semantics. *(Recommended: additive v1 now.)*
2. **License.** MIT or Apache-2.0. *(Recommended: Apache-2.0 for the patent grant, or
   MIT/Apache-2.0 dual.)*
3. **Platform order.** Linux first, macOS second, Windows third. *(Recommended: Linux + macOS
   in 1.0, Windows after.)*
4. **Dependency budget.** Add `regex`/`ignore` for search, `similar` only if the existing diff
   code is insufficient. *(Recommended: add the two small crates; avoid a framework.)*
5. **Web scope.** Keep the web UI local and single-user; use ACP for editor integration.
   *(Recommended.)*
6. **ACP SDK.** Use the official Rust SDK if it is stable; otherwise implement the small
   JSON-RPC surface directly. *(Recommended: SDK if it compiles cleanly, otherwise direct.)*
7. **Model/provider strategy.** Keep OpenAI-compatible + Anthropic as the base; add
   Responses/Open Responses and fallback chains after 0.3. *(Recommended.)*

---

## 13. Sources

### Reference agents

- OpenCode: <https://opencode.ai/docs/>, <https://github.com/sst/opencode>
- Charm Crush: <https://github.com/charmbracelet/crush>, <https://crush.charm.land/>
- Block Goose: <https://block.github.io/goose/>, <https://github.com/block/goose>
- OpenAI Codex: <https://developers.openai.com/codex/>, <https://github.com/openai/codex>
- Claude Code: <https://code.claude.com/docs/>
- Aider: <https://aider.chat/docs/>
- Cline: <https://docs.cline.bot/>
- Gemini CLI: <https://geminicli.com/docs/>

### Protocols and conventions

- Agent Client Protocol: <https://agentclientprotocol.com/protocol/v1/overview>
- Model Context Protocol: <https://modelcontextprotocol.io/specification/2026-07-28>
- `AGENTS.md`: <https://agents.md/>
- Agent Skills: <https://agentskills.io/specification>
- Claude Code hooks: <https://code.claude.com/docs/en/hooks>
- Claude Code checkpoints: <https://code.claude.com/docs/en/checkpointing>
- Claude Code headless: <https://code.claude.com/docs/en/headless>
- Codex non-interactive: <https://developers.openai.com/codex/noninteractive>

### Agent design

- Anthropic, "Building effective agents": <https://www.anthropic.com/research/building-effective-agents>
- Anthropic, "Effective context engineering for AI agents":
  <https://www.anthropic.com/research/effective-context-engineering-for-ai-agents>

### Typic files inspected

- `crates/typic-core/src/runtime.rs`
- `crates/typic-core/src/tools/*`
- `crates/typic-core/src/skills.rs`
- `crates/typic-core/src/mcp.rs`
- `crates/typic-core/src/provider.rs`
- `crates/typic-service/src/service.rs`
- `crates/typic-service/src/config.rs`
- `crates/typic-service/src/undo.rs`
- `crates/typic-cli/src/tui/*`
- `crates/typic-cli/src/web.rs`
- `crates/typic-protocol/src/wire.rs`
- `docs/protocol.md`
- `README.md`
- `config/typic.example.toml`
