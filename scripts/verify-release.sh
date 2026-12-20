#!/usr/bin/env bash
# Rebuild bin/ocypusd from source in the pinned Arch Linux container and compare
# it byte-for-byte with the committed helper. With --update, replace
# bin/ocypusd and bin/ocypusd.sha256 from the current working tree instead.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# Digest for the manifest list tagged base-devel-20261213.0.638843.
IMAGE="docker.io/library/archlinux@sha256:77c25013573c376b92eb96021aa0e2920d7430c0cb81c44dcfe98838d4b05b4a"
MODE="verify"

case "${1:-}" in
  "")
    ;;
  --update)
    MODE="update"
    ;;
  -h | --help)
    echo "Usage: verify-release.sh [--update]"
    echo "  (no args)  rebuild from HEAD in the pinned container and compare bin/ocypusd"
    echo "  --update   rebuild from the working tree and replace bin/ocypusd + checksum"
    exit 0
    ;;
  *)
    echo "verify-release.sh: unknown option: $1" >&2
    exit 1
    ;;
esac

RUNTIME="${CONTAINER_RUNTIME:-}"
if [ -z "$RUNTIME" ]; then
  RUNTIME="$(command -v podman || command -v docker || true)"
fi
if [ -z "$RUNTIME" ]; then
  echo "verify-release.sh: podman or docker is required" >&2
  exit 1
fi

TMP="$(mktemp -d)"
cleanup() {
  rm -rf "$TMP" 2>/dev/null || true
}
trap cleanup EXIT

COMMIT="$(git -C "$ROOT" rev-parse --verify 'HEAD^{commit}')"
if [ "$MODE" = "update" ]; then
  (cd "$ROOT" && git ls-files -co --exclude-standard -z | tar --null -T - -cf -) | tar -x -C "$TMP"
else
  git -C "$ROOT" archive "$COMMIT" | tar -x -C "$TMP"
fi

"$RUNTIME" run --rm -v "$TMP":/src -w /src "$IMAGE" bash -lc '
set -euo pipefail
# Pinned toolchain environment used for the committed release helper.
pacman -U --noconfirm --disable-download-timeout \
  https://archive.archlinux.org/packages/c/compiler-rt/compiler-rt-23.1.7-3-x86_64.pkg.tar.zst \
  https://archive.archlinux.org/packages/l/libedit/libedit-20260512_3.1-1-x86_64.pkg.tar.zst \
  https://archive.archlinux.org/packages/l/libgit2/libgit2-1%3A1.9.8-1-x86_64.pkg.tar.zst \
  https://archive.archlinux.org/packages/l/lld/lld-23.1.7-3-x86_64.pkg.tar.zst \
  https://archive.archlinux.org/packages/l/llhttp/llhttp-9.3.1-1-x86_64.pkg.tar.zst \
  https://archive.archlinux.org/packages/l/llvm/llvm-23.1.7-3-x86_64.pkg.tar.zst \
  https://archive.archlinux.org/packages/l/llvm-libs/llvm-libs-23.1.7-3-x86_64.pkg.tar.zst \
  https://archive.archlinux.org/packages/l/llvm-lit/llvm-lit-23.1.7-3-x86_64.pkg.tar.zst \
  https://archive.archlinux.org/packages/r/rust/rust-1%3A1.100.1-2-x86_64.pkg.tar.zst >/dev/null
rustc --version
./scripts/build-release.sh
'

if [ "$MODE" = "update" ]; then
  mkdir -p "$ROOT/bin"
  cp "$TMP/bin/ocypusd" "$ROOT/bin/ocypusd"
  chmod 755 "$ROOT/bin/ocypusd"
  (cd "$ROOT" && sha256sum bin/ocypusd > bin/ocypusd.sha256)
  echo "updated bin/ocypusd: $(cut -d' ' -f1 "$ROOT/bin/ocypusd.sha256")"
  exit 0
fi

# Compare only against blobs committed at $COMMIT, never the working tree.
mkdir -p "$TMP/committed/bin"
git -C "$ROOT" cat-file blob "$COMMIT:bin/ocypusd" > "$TMP/committed/bin/ocypusd"
git -C "$ROOT" cat-file blob "$COMMIT:bin/ocypusd.sha256" > "$TMP/committed/bin/ocypusd.sha256"

EXPECTED="$(sha256sum "$TMP/committed/bin/ocypusd" | awk '{print $1}')"
ACTUAL="$(sha256sum "$TMP/bin/ocypusd" | awk '{print $1}')"
echo "commit:                $COMMIT"
echo "committed bin/ocypusd: $EXPECTED"
echo "rebuilt bin/ocypusd:   $ACTUAL"
if ! cmp -s "$TMP/committed/bin/ocypusd" "$TMP/bin/ocypusd"; then
  echo "verify-release.sh: rebuilt helper does not match committed bin/ocypusd" >&2
  exit 1
fi
(cd "$TMP/committed" && sha256sum -c bin/ocypusd.sha256)
echo "OK: bin/ocypusd matches source at $COMMIT"
