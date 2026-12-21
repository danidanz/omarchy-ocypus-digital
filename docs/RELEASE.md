# Release helper verification

The repository ships a prebuilt helper at `bin/ocypusd` so the standard
`omarchy plugin add https://github.com/danidanz/omarchy-ocypus-digital.git --enable`
install works without a Rust toolchain. This page explains how to verify that
the committed binary matches the source revision.

## What is committed

- `backend/`: Rust source for `ocypusd`, with exact crate versions in
  `backend/Cargo.lock`.
- `scripts/build-release.sh`: builds the release binary with local absolute
  paths remapped and strips symbols before writing `bin/ocypusd`.
- `bin/ocypusd`: stripped Linux x86_64 release binary.
- `bin/ocypusd.sha256`: SHA-256 checksum for `bin/ocypusd`.
- `scripts/verify-release.sh`: rebuilds from source in a pinned container and
  compares the result byte-for-byte with the committed binary.

## Pinned build environment

The official `bin/ocypusd` is built in:

- Container image: `docker.io/library/archlinux@sha256:77c25013573c376b92eb96021aa0e2920d7430c0cb81c44dcfe98838d4b05b4a`
  (the manifest list tagged `base-devel-20261213.0.638843`, pinned by digest)
- Toolchain and libraries fetched from `archive.archlinux.org` at exact
  versions listed in `scripts/verify-release.sh` (Rust `1:1.100.1-2`, LLVM
  `23.1.7-3`, binutils `2.47-4`, glibc `2.44+r95+ga19add984c22-1`).
- Build command: `./scripts/build-release.sh` with `--locked` Cargo resolution
  and `--remap-path-prefix` so the checkout location does not affect the output.

Building with the same pinned environment twice produces the same SHA-256:

```
de840ea915fa6e63a50646377f91f37ea34f0f339960813c985cfd11e7cff7dc  bin/ocypusd
```

Native builds with `./scripts/build-release.sh` on another system can produce
different bytes because compiler, libc, and linker package versions differ.
Use the pinned-container script for the committed release binary.

## Verify the committed binary

Requires `podman` or `docker` and network access to pull the pinned image and
packages, plus Cargo crate downloads:

```bash
./scripts/verify-release.sh
```

The script exports the exact `HEAD` commit with `git archive`, builds
`bin/ocypusd` inside the digest-pinned container, compares it byte-for-byte
with the `bin/ocypusd` blob committed at `HEAD` (never the working-tree file),
checks the committed `bin/ocypusd.sha256` blob, and exits non-zero on any
mismatch. It prints the commit and both checksums on success.

The `Verify release helper` GitHub Actions workflow runs the same script on
every push and pull request (and can be started manually), so the rebuild
result and matching checksums are recorded in a public workflow log tied to
the exact commit.

Quick checksum check without rebuilding:

```bash
sha256sum -c bin/ocypusd.sha256
```

## Update the release binary

After changing `backend/`, bump the versions in `backend/Cargo.toml` and
`manifest.json`, then rebuild and commit the binary and checksum:

```bash
./scripts/verify-release.sh --update
git add bin/ocypusd bin/ocypusd.sha256
```

`--update` builds the current working tree in the pinned container and writes
`bin/ocypusd` plus `bin/ocypusd.sha256`.
