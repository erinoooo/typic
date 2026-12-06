# Development and releases

## Prerequisites

- Rust 1.85 or newer
- `rustfmt` and `clippy`
- Linux with bubblewrap for exercising sandboxed commands

## Build and test

```sh
cargo build --release --locked
cargo test --workspace --locked
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
```

The demo provider needs no key:

```sh
cargo run -- --socket /tmp/typic-dev.sock
```

The setup page can use `demo` to exercise approvals and tools offline.

## Versioning

The workspace version in `Cargo.toml` is the only source of truth.

- New feature: minor bump (`0.6.0` → `0.7.0`)
- Fix/internal change: patch bump (`0.6.0` → `0.6.1`)
- Breaking protocol/config: next minor + migration notes while pre-1.0

Update `CHANGELOG.md`, `docs/protocol.md` examples and `docs/protocol.schema.json` when
applicable before the final verification.

## Protocol changes

1. Add types/requests/events in `crates/typic-protocol/src/wire.rs`.
2. Handle the request in `typic-service` and emit events.
3. Add a service integration test using `Service::dispatch`.
4. Update `docs/protocol.md`.
5. Regenerate the schema:

   ```sh
   cargo run --release -- protocol schema > docs/protocol.schema.json
   ```

## Release process

1. Bump the workspace version and update the changelog.
2. Run the full verification above.
3. Build the release binary:

   ```sh
   cargo build --release --locked
   ```

4. Package it (from the repository root):

   ```sh
   version=$(cargo metadata --no-deps --format-version 1 | jq -r '.packages[] | select(.name=="typic") | .version')
   mkdir -p dist/typic-${version}
   cp target/release/typic dist/typic-${version}/
   cp README.md LICENSE CHANGELOG.md install.sh dist/typic-${version}/
   cp -r assets dist/typic-${version}/
   cp config/typic.example.toml dist/typic-${version}/config.example.toml
   tar -C dist -czf dist/typic-linux-x86_64.tar.gz typic-${version}
   cp dist/typic-linux-x86_64.tar.gz dist/typic-v${version}-x86_64-unknown-linux-gnu.tar.gz
   (cd dist && sha256sum typic-linux-x86_64.tar.gz \
     typic-v${version}-x86_64-unknown-linux-gnu.tar.gz > SHA256SUMS)
   ```

5. Tag and push:

   ```sh
   git tag -a v${version} -m "Typic ${version}"
   git push origin main
   git push origin v${version}
   ```

6. Create the GitHub release:

   ```sh
   gh release create v${version} \
     dist/typic-linux-x86_64.tar.gz \
     dist/typic-v${version}-x86_64-unknown-linux-gnu.tar.gz \
     dist/SHA256SUMS \
     --title "Typic ${version}" \
     --notes-file CHANGELOG.md
   ```

## Repository layout

```
crates/          Rust workspace
config/          example settings
docs/            user, protocol and architecture documentation
sdk/python/      small Python client
sdk/typescript/  small TypeScript client
.github/         CI
```
