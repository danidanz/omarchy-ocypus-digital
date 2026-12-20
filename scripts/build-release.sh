#!/usr/bin/env bash
# Build the release helper and write the stripped Linux x86_64 binary to
# bin/ocypusd. Commit that binary after changing backend/ so the standard
# `omarchy plugin add <git-url> --enable` flow ships a ready-to-run helper.
# For the pinned container build used by the committed binary and its
# byte-for-byte verification, see scripts/verify-release.sh and docs/RELEASE.md.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

command -v cargo >/dev/null || { echo "build-release.sh: cargo is required" >&2; exit 1; }
command -v strip >/dev/null || { echo "build-release.sh: strip is required" >&2; exit 1; }

if [ "$(uname -s)/$(uname -m)" != "Linux/x86_64" ]; then
  echo "build-release.sh: warning: bin/ocypusd is normally built on Linux x86_64" >&2
fi

# Remove absolute local paths from diagnostics/panic strings.
REMAP="--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo --remap-path-prefix=$ROOT=."
if [ -n "${RUSTFLAGS:-}" ]; then
  REMAP="$RUSTFLAGS $REMAP"
fi
RUSTFLAGS="$REMAP" cargo build --release --locked --manifest-path backend/Cargo.toml

mkdir -p bin
strip --strip-all backend/target/release/ocypusd -o bin/ocypusd
chmod 755 bin/ocypusd
echo "wrote $ROOT/bin/ocypusd ($(stat -c %s bin/ocypusd) bytes)"
