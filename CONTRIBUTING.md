# Contributing

Thanks for helping improve Typic.

## Before you start

- Read [`CLAUDE.md`](CLAUDE.md) for the architecture and design principles.
- Read [`docs/architecture.md`](docs/architecture.md) and [`docs/protocol.md`](docs/protocol.md)
  before changing the runtime or wire format.
- Check the roadmap in [`docs/roadmap.md`](docs/roadmap.md) for direction.

## Development

```sh
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
```

Run the TUI against a demo provider:

```sh
cargo run -- --socket /tmp/typic-dev.sock
```

The first-run setup can use the offline `demo` provider, so no key is required.

## Versioning

The workspace version in the root `Cargo.toml` is the only version. Do not hard-code it.

- New user-facing feature: bump the minor version (`0.4.1` → `0.5.0`).
- Fix or internal change: bump the patch version (`0.4.1` → `0.4.2`).
- Breaking protocol/configuration change: next minor plus migration notes.

Update `CHANGELOG.md` and any protocol examples before the final test/build pass.

## Protocol changes

- Prefer additive changes; old clients should keep working.
- Add wire types and tests in `crates/typic-protocol`.
- Regenerate the schema with `typic protocol schema > docs/protocol.schema.json`.
- Update `docs/protocol.md`.
- Add a service integration test that drives the new request/event through `Service::dispatch`.

## Security

Do not commit API keys, tokens, private keys, or personal session data. Use the demo provider or
environment variables for tests. Report vulnerabilities privately as described in
[`SECURITY.md`](SECURITY.md).

## Pull requests

- Keep commits focused and explain the user-visible effect.
- Include tests for behaviour changes.
- Mention the version bump and any protocol change in the description.
- Run the full test, clippy and format commands above.
