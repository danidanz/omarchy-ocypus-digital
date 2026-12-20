# Agent Guide

Guidance for AI coding agents working in this repository. Read `README.md`,
`CONTRIBUTING.md` and `docs/DESIGN.md` before making changes.

## Project facts

- This is an Omarchy shell plugin, id `danidanz.ocypus-digital`, made of a QML
  bar widget (`BarWidget.qml`) and a Rust helper (`backend/`, binary `ocypusd`).
- Standard install is `omarchy plugin add <git-url> --enable`; Omarchy clones
  and enables the repo without running build scripts. `bin/ocypusd` is a
  committed stripped Linux x86_64 release binary built from `backend/`, with
  its checksum in `bin/ocypusd.sha256`.
- The official binary is built and verified byte-for-byte in a pinned Arch
  Linux container via `scripts/verify-release.sh` (see `docs/RELEASE.md`).
  After backend changes, bump `backend/Cargo.toml` and `manifest.json`
  versions, run `./scripts/verify-release.sh --update`, then run
  `./scripts/verify-release.sh`, and commit `bin/ocypusd` with the checksum.
  A new helper shuts down an older-version instance and takes over its socket.
- `scripts/install.sh` is the plain-copy development path. It must never
  replace or remove a git-managed `omarchy plugin add` checkout (clone,
  linked worktree or separate git directory), and must require
  `omarchy plugin validate` to pass on a staged replacement before switching
  folders.
- Only the Ocypus iota A40 is supported: USB ID `1A2C:434D`, display interface
  usage page `0xFF01`, logical frame `07 FF FF <hundreds> <tens> <ones>` padded
  to the 64-byte HID report (report ID 7 + 63-byte payload).
- Do not add other device IDs or frame formats without real hardware captures
  and test vectors.
- The plugin is public and MIT licensed. Do not include vendor binaries,
  extracted vendor code, personal hostnames, secrets or local paths in code,
  docs, issues or commits.

## Hard rules

- Never require root in `ocypusd` and never open hidraw interfaces other than
  the cooler's display interface (usage page `0xFF01`). Never reset or write
  any USB device other than the A40 (`1A2C:434D`).
- The udev rule grants `uaccess` to both the hidraw node and the A40's usbfs
  device node; the usbfs node is only for `USBDEVFS_RESET` when a write stalls.
- Never launch a second Quickshell process from the plugin.
- Keep the plugin ID unless you also update every command, path and doc that
  references it; marketplace IDs are permanent.
- Keep `manifest.json`, `README.md`, `LICENSE`, `preview.png`, and `docs/` in
  sync with behaviour changes.
- No symlinks inside the plugin folder.
- Keep user-facing text in `i18n/en.json`; set `textFormat: Text.PlainText`
  on every `Text`.
- Keep keyboard access working alongside mouse input for every control.
- Support both horizontal and vertical bars (`root.vertical`, `root.fixedEdge`)
  and let the bar supply theme colours. Use `Commons.Color.*`, `Style.space()`
  and `Style.font.*`, never unqualified `Color.*`.

## Development workflow

Run these before claiming a change is done:

```bash
./scripts/verify-release.sh
cargo test --release --manifest-path backend/Cargo.toml
python3 tests/test_ipc.py bin/ocypusd
qmllint -I /usr/share/omarchy/shell BarWidget.qml
omarchy plugin validate .
```

Use the installed copy for live tests:

```bash
./scripts/install.sh
omarchy restart shell
omarchy-shell shell toggle danidanz.ocypus-digital
```

`omarchy restart shell` is needed after replacing QML files because the running
shell can keep an old compiled component cached. `scripts/install.sh` is the
plain-copy local development installer; normal users install with
`omarchy plugin add` and update with `omarchy plugin update`. `tests/test_ipc.py`
must keep using temporary `XDG_CONFIG_HOME` and `XDG_RUNTIME_DIR` directories.
Standard installs need `scripts/udev/70-ocypus-iota-a40.rules` installed once
with `sudo` for the LCD output; document that step in README changes.

## Change checklist

- Protocol or sensor change: add or update Rust unit tests and
  `docs/DESIGN.md`; rebuild and commit `bin/ocypusd`.
- Backend change: bump `backend/Cargo.toml` and `manifest.json` versions,
  rebuild `bin/ocypusd` and `bin/ocypusd.sha256` with
  `./scripts/verify-release.sh --update`, then run
  `./scripts/verify-release.sh` and `tests/test_ipc.py bin/ocypusd`.
- Settings, commands, shortcuts or behaviour change: update `README.md` and
  `i18n/en.json`.
- UI change: update `preview.png` if the popup or bar widget visibly changed.
- Hardware-related claim: state which cooler was tested and what was verified;
  mark untested paths clearly.
- Keep commits focused with clear commit messages.
