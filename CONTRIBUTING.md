# Contributing

Thanks for helping improve Ocypus Digital for Omarchy. Bug reports, sensor
fixes, documentation improvements and support for other Ocypus coolers are
all welcome.

This is a small, unaffiliated community project. Please keep changes focused
and describe how you tested them. AI coding agents should also read
[AGENTS.md](AGENTS.md) for project-specific rules and checks.

## Reporting a bug

Open an issue with:

- Your Omarchy version and the output of `omarchy --version` (if available).
- The plugin version from `manifest.json`.
- Whether an Ocypus iota A40 is attached, and the output of
  `lsusb | grep -i 1a2c`.
- The relevant lines from `ocypusd --once` or the popup error message.
- What you expected and what happened instead.

For sensor problems, include your CPU and GPU model and the sensor names
shown in `/sys/class/hwmon/*/name` and `temp*_label`. Do not paste secrets,
tokens, private hostnames or full home directory paths.

## Development setup

Requirements:

- Omarchy with the Quickshell shell (`qs.Ui` widget kit).
- A Rust toolchain (`cargo`) and `strip` to rebuild `ocypusd`.
- Optional: Python 3 for the socket integration test.
- Optional: an Ocypus iota A40 for hardware checks.

The repository ships a stripped prebuilt `bin/ocypusd` so standard users can
install with `omarchy plugin add` without Rust. The committed binary is built
and verified in the pinned Arch Linux container described in
[`docs/RELEASE.md`](docs/RELEASE.md). After changing `backend/`, commit the
source changes, rebuild the official binary, and commit the binary with its
checksum:

```bash
./scripts/verify-release.sh --update
./scripts/verify-release.sh
cargo test --release --manifest-path backend/Cargo.toml
python3 tests/test_ipc.py bin/ocypusd
```

A native `./scripts/build-release.sh` is available for quick development
builds, but may differ byte-for-byte from the pinned-container release binary.

Standard install and update use Omarchy's plugin manager:

```bash
omarchy plugin add https://github.com/danidanz/omarchy-ocypus-digital.git --enable
omarchy plugin update danidanz.ocypus-digital
```

For local development, `./scripts/install.sh` builds `ocypusd` from the
checkout and installs a plain (non-git) copy into your local Omarchy plugins
folder. It requires `omarchy plugin validate` on the staged replacement before
switching folders, refuses to replace or remove any git-managed checkout
(clone, linked worktree or separate git directory), and stops any old helper
only after validation passes. `omarchy restart shell` is recommended
after replacing plugin QML files, because the running shell can keep an old
compiled component cached.

Useful checks:

```bash
omarchy plugin validate .
omarchy plugin validate ~/.config/omarchy/plugins/danidanz.ocypus-digital
omarchy agent look plugin ~/.config/omarchy/plugins/danidanz.ocypus-digital --out /tmp/ocypus.png
```

## Project layout

- `BarWidget.qml`: the bar button, popup, keyboard handling and socket
  client. It uses the Omarchy `qs.Ui` components (`BarIconButton`,
  `KeyboardPanel`, `PanelKeyCatcher`, `ButtonGroup`) and `i18n/en.json` for
  user-facing strings.
- `backend/src/`: the Rust helper `ocypusd`.
  - `sensors.rs`: reads `/proc` and `/sys`, with an `nvidia-smi` fallback.
  - `hid.rs`: finds the A40 display interface, builds the 6-byte frame and
    writes it to hidraw.
  - `main.rs`: socket server, commands, state broadcast and lifecycle.
  - `config.rs`: `config.json` load/save under the XDG config directory.
- `bin/ocypusd`: stripped prebuilt Linux x86_64 helper committed for the
  standard `omarchy plugin add` install.
- `bin/ocypusd.sha256`: checksum of the committed helper.
- `scripts/build-release.sh`: native release build with local paths remapped
  and symbols stripped into `bin/ocypusd`.
- `scripts/verify-release.sh`: pinned-container rebuild and byte-for-byte
  comparison (or `--update` to regenerate `bin/ocypusd` and its checksum).
- `scripts/install.sh`: from-source build, validated staged plain-copy install,
  uninstall and safe stopping of old helper processes.
- `scripts/udev/`: the `uaccess` udev rule for the cooler.
- `docs/RELEASE.md`: pinned build environment, checksum and verification steps.
- `tests/test_ipc.py`: end-to-end socket protocol test with temporary config
  and runtime directories.
- `docs/DESIGN.md`: protocol details, IPC schema and design decisions.

## Coding guidelines

- **Rust:** keep the helper dependency-light and warning-free. Run
  `cargo test --release` and `python3 tests/test_ipc.py bin/ocypusd` before
  opening a pull request. Add or update unit or protocol tests for frame
  encoding, parsing, IPC or maths changes. After changing `backend/`, bump
  `backend/Cargo.toml` and `manifest.json` versions, then run
  `./scripts/verify-release.sh --update` and `./scripts/verify-release.sh`,
  and commit `bin/ocypusd` plus `bin/ocypusd.sha256` with the source change;
  running helpers then hand over to the new binary. Never require root and
  never open hidraw interfaces other than the cooler display interface.
- **QML:** follow the existing `qs.Ui` patterns, keep all visible text
  translatable through `i18n/en.json`, and set `textFormat: Text.PlainText`
  on every `Text`. Avoid shadowing root properties such as `visible`,
  `state`, `width`, `opacity` or `enabled`. Keep mouse and keyboard access
  working together: new controls should be reachable with the keyboard.
- **Python tests:** use temporary `XDG_CONFIG_HOME` and `XDG_RUNTIME_DIR`
  directories and never touch the user's real settings or cooler.
- **Commits:** make focused commits with a clear message. By contributing you
  agree that your changes are licensed under the repository's MIT license.

## Adding or testing another cooler model

Only the Ocypus iota A40 is currently supported. Other Ocypus models may use
different USB IDs, different hidraw usage pages, or a different frame format.

If you own another model and want to help, an issue with the following is a
great start:

1. `lsusb` output for the cooler, and the output of
   `udevadm info --query=all --name=/dev/hidrawN` for its hidraw nodes.
2. The HID report descriptor or usage page for each interface (for example
   from `lsusb -v` or `hidrd`), so we can tell which interface is the display.
3. The frames the vendor app writes to the display while changing
   temperature, unit and target.

Please do not open pull requests that add a device ID without a verified frame
format and at least one captured hardware result. Do not include vendor
binaries, extracted application code or proprietary assets in issues or pull
requests.

## Pull requests

- Explain what changed and why.
- List the checks you ran (`cargo test`, `tests/test_ipc.py`,
  `omarchy plugin validate`, live shell test). If `backend/` changed, confirm
  `bin/ocypusd` and `bin/ocypusd.sha256` were rebuilt with
  `./scripts/verify-release.sh --update` and pass `./scripts/verify-release.sh`.
- State which hardware you tested on (at least the cooler model and whether
  it was attached and writing frames), or say clearly that hardware was not
  exercised.
- Update `README.md` or `docs/DESIGN.md` when behaviour, settings, commands
  or protocols change.
- Keep unrelated formatting or refactoring changes out of the pull request.
