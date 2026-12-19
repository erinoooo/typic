# Changelog

All notable changes to Typic. Versions follow semantic versioning while the project is pre-1.0:
new features bump the minor version, fixes bump the patch version.

## 0.6.1

### Fixed

- The favicon used a standalone lowercase `t`, which read as a cross. The compact mark is now
  a prompt chevron and cursor (`›▌`), matching the message box. The wordmark is unchanged.

## 0.6.0

### Added

- A visual identity: the `typic▌` wordmark, the line “Less harness, more work.”, a branded
  empty chat in the terminal and browser, a real favicon, README banners, and a social card.
- [`docs/identity.md`](docs/identity.md) records the name, mark, colour meanings, type and
  voice, so new screens and copy have something to follow.

### Changed

- The README leads with what Typic believes instead of a feature list.

## 0.5.0

### Added

- A one-line Linux installer:
  `curl -fsSL https://raw.githubusercontent.com/erinoooo/typic/main/install.sh | sh`.
  It selects the archive for the machine's architecture, verifies the release checksum, and
  installs to `~/.local/bin` (override with `TYPIC_INSTALL_DIR` or pin with `TYPIC_VERSION`).
- The installer is included in the repository and documented in the README and install guide.

## 0.4.1

### Fixed

- Session titles were erased on the next turn by stale metadata updates. Titles now survive
  every metadata write, and older sessions recover their title from the first user prompt.
- Used chats were hidden from `/resume` after their title was lost. Existing chats reappear.
- `/resume` now defaults to the current project folder; `Tab` shows all folders.
- Empty sessions created by opening Typic and quitting are deleted instead of accumulating.
- Session lists show the prompt title, project folder, selected model, and age.
- `/redo` restores the messages and files removed by `/rewind`.

### Changed

- Named themes (`default`, `light`, `nord`, `mono`) and configurable `[keys]`.
- LSP diagnostics, background shell jobs, and the core 2026 MCP path are available.
- Large experience release from 0.2.0: surgical edits, search, project rules, plan mode,
  checkpoints, permissions, hooks, subagents, attachments, budgets, audit, ACP, headless mode,
  remote TCP transport, protocol schema, and Python/TypeScript clients.

## 0.4.0

- Inline slash-command suggestions with descriptions, arrow navigation, and Tab completion.
- Custom commands included in suggestions.

## 0.3.0

- Redoable rewind, configurable keys, named themes, background jobs, LSP diagnostics, and the
  2026 MCP stateless path.
- Resume/title reliability fixes.

## 0.2.0

- The first complete-experience release: edit/search tools, AGENTS.md, plan/todo, fork,
  permissions rules, attachments, cost caps, audit, hooks, subagents, MCP HTTP/persistent,
  `typic exec`, `typic acp`, `typic doctor`, web uploads, and protocol SDKs.

## 0.1.0

- Initial service, protocol, TUI, provider catalogue, sandbox, sessions, and web UI.
