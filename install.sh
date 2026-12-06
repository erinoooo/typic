#!/bin/sh
# Install Typic, a small AI coding agent: https://github.com/erinoooo/typic
#
#   curl -fsSL https://raw.githubusercontent.com/erinoooo/typic/main/install.sh | sh
#
# Environment variables:
#   TYPIC_VERSION       release to install, for example 0.5.0 (default: latest)
#   TYPIC_INSTALL_DIR   where to put the binary (default: ~/.local/bin)

set -eu

repo="erinoooo/typic"
version="${TYPIC_VERSION:-latest}"
install_dir="${TYPIC_INSTALL_DIR:-$HOME/.local/bin}"

say() { printf '%s\n' "$*"; }
fail() { printf 'typic: %s\n' "$*" >&2; exit 1; }

[ "$(uname -s 2>/dev/null || true)" = "Linux" ] ||
    fail "Typic supports Linux only for now. See https://github.com/$repo"

case "$(uname -m 2>/dev/null || true)" in
    x86_64 | amd64) arch=x86_64 ;;
    aarch64 | arm64) arch=aarch64 ;;
    *) fail "unsupported architecture: $(uname -m). Build from source: https://github.com/$repo" ;;
esac

command -v tar >/dev/null 2>&1 || fail "tar is required"

if command -v curl >/dev/null 2>&1; then
    download() { curl -fsSL "$1" -o "$2"; }
elif command -v wget >/dev/null 2>&1; then
    download() { wget -qO "$2" "$1"; }
else
    fail "curl or wget is required"
fi

if [ "$version" = "latest" ]; then
    base="https://github.com/$repo/releases/latest/download"
else
    case "$version" in
        v*) ;;
        *) version="v$version" ;;
    esac
    base="https://github.com/$repo/releases/download/$version"
fi

asset="typic-linux-$arch.tar.gz"
tmp="$(mktemp -d "${TMPDIR:-/tmp}/typic-install.XXXXXX")"
trap 'rm -rf "$tmp"' EXIT HUP INT TERM

say "Downloading Typic for Linux $arch ($version)"
download "$base/$asset" "$tmp/$asset" ||
    fail "no $arch build at $base/$asset. See https://github.com/$repo/releases"

# Verify the archive when the release publishes checksums. Minimal systems without a
# SHA-256 tool still get an install, just without the check.
if download "$base/SHA256SUMS" "$tmp/SHA256SUMS" 2>/dev/null; then
    if command -v sha256sum >/dev/null 2>&1; then
        check="sha256sum -c"
    elif command -v shasum >/dev/null 2>&1; then
        check="shasum -a 256 -c"
    else
        check=""
        say "No sha256sum or shasum found; skipping checksum verification"
    fi
    if [ -n "$check" ]; then
        (cd "$tmp" && grep " $asset\$" SHA256SUMS > "$asset.sum" && $check "$asset.sum" >/dev/null) ||
            fail "checksum verification failed for $asset"
    fi
fi

tar -xzf "$tmp/$asset" -C "$tmp" || fail "could not extract $asset"
[ -f "$tmp/typic" ] || fail "the archive did not contain typic"
chmod 755 "$tmp/typic"

mkdir -p "$install_dir" || fail "could not create $install_dir"
# Swap by rename so a running service keeps its old inode and keeps working.
cp "$tmp/typic" "$install_dir/.typic.new.$$"
chmod 755 "$install_dir/.typic.new.$$"
mv -f "$install_dir/.typic.new.$$" "$install_dir/typic" || fail "could not install to $install_dir"

installed="$("$install_dir/typic" --version 2>/dev/null || echo typic)"
say "Installed $installed to $install_dir/typic"

case ":$PATH:" in
    *":$install_dir:"*) ;;
    *) say "Add it to PATH: export PATH=\"$install_dir:\$PATH\"" ;;
esac

say "Next: cd into a project and run typic"
