# Installation

Typic is currently supported on Linux. macOS and Windows are not yet supported because commands
use bubblewrap and the service uses Unix sockets.

## Requirements

- Linux x86_64 or aarch64
- [bubblewrap](https://github.com/containers/bubblewrap) for sandboxed commands
  (`sudo apt install bubblewrap` on Debian/Ubuntu)
- An API key for a cloud provider, or a local OpenAI-compatible server
- Rust 1.85+ only when building from source

Without bubblewrap, Typic still reads and changes files in the workspace, but commands are
switched off and the header says so.

## One-line installer

```sh
curl -fsSL https://raw.githubusercontent.com/erinoooo/typic/main/install.sh | sh
```

The script picks the archive for your architecture, verifies it against the release's
`SHA256SUMS`, and installs `typic` to `~/.local/bin`. It needs `curl` or `wget`, and `tar`.

| Variable | Meaning |
|---|---|
| `TYPIC_INSTALL_DIR` | install somewhere else, for example `/usr/local/bin` |
| `TYPIC_VERSION` | install a specific release, for example `0.6.0` |

```sh
curl -fsSL https://raw.githubusercontent.com/erinoooo/typic/main/install.sh |
  TYPIC_INSTALL_DIR="$HOME/bin" sh
```

Put the install directory on `PATH` if it is not already there.

## Release tarball

```sh
curl -L -o typic.tar.gz \
  https://github.com/erinoooo/typic/releases/latest/download/typic-linux-x86_64.tar.gz
tar -xzf typic.tar.gz
install -Dm755 typic ~/.local/bin/typic
typic --version
```

## From source

```sh
git clone https://github.com/erinoooo/typic.git
cd typic
cargo build --release --locked
install -Dm755 target/release/typic ~/.local/bin/typic
```

## First run

```sh
cd ~/projects/my-app
typic
```

Typic starts its background service, opens the provider page, and saves the chosen model. The
offline `demo` provider works without a key if you want to try the interface.

Useful checks:

```sh
typic doctor       # settings, sandbox, service and version
typic sessions     # saved chats with titles, folders and models
typic network      # show or set command network access
```

## Updating

```sh
typic stop
# install the new binary as above
typic --version
```

Your settings and chats are kept in `~/.config/typic` and `~/.local/share/typic`.

## Where things live

| Path | Contents |
|---|---|
| `~/.config/typic/config.toml` | providers, permissions, hooks, MCP, LSP, UI and keys |
| `~/.config/typic/keys/` | API keys, private to your user |
| `~/.local/share/typic/sessions/` | session history |
| `~/.local/share/typic/audit.jsonl` | tool and approval audit records |
| `~/.local/state/typic/typic.log` | service log |
| `~/.cache/typic/models.json` | cached models.dev catalogue |

## Uninstalling

```sh
typic stop
rm ~/.local/bin/typic
# optional: remove settings and chats
rm -rf ~/.config/typic ~/.local/share/typic ~/.local/state/typic ~/.cache/typic
```
