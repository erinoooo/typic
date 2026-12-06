# Security

## Supported versions

Security fixes are made on the latest release. The current line is **0.4.x**.

## Reporting a vulnerability

Please do not open a public issue for a vulnerability.

Use GitHub's private vulnerability reporting on the repository:

<https://github.com/erinoooo/typic/security/advisories/new>

Include the affected version, steps to reproduce, impact, and any suggested fix. Do not include
real API keys or private session data.

## Security model

- Model-generated actions are untrusted until the runtime authorizes them.
- File tools are confined to the chat's workspace. Credential-looking files are refused.
- Commands run in a bubblewrap sandbox with system programs read-only and the workspace at
  `/work`. Network access is `off`, `trusted` (host allowlist) or `full`.
- Permissions and sandbox checks are enforced by the service, not by the model.
- MCP servers are configured programs. Stdio servers run as normal host processes; only
  configure servers you trust. OAuth for remote MCP is not implemented yet.
- The remote TCP transport uses a bearer token but no transport encryption. Use it on loopback
  or through a tunnel.
- Session files and API key files are private to the owning user.

## Dependencies

Typic has a deliberately small dependency set. Please report a vulnerable dependency through
the same private advisory flow; do not commit exploits or live credentials.
