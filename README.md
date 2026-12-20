# Ocypus Digital for Omarchy

An Omarchy bar widget that puts the Ocypus iota A40 CPU cooler's round LCD and
your machine's live temperatures in the top bar. It is the Omarchy-native
sibling of the Electron *Ocypus Digital 2.0.6* port: a thin QML widget backed
by a small Rust helper, `ocypusd`, with no Electron, no Chromium and no root
daemon.

![Ocypus Digital popup on the Omarchy bar](preview.png)

- **Bar**: thermometer glyph plus the temperature currently being sent to the
  cooler (`65°C`). Dimmed when no cooler is attached, so the reading still
  works on machines without an A40.
- **Popup**: large reading for the selected target (CPU or GPU), both
  temperatures, CPU/GPU and °C/°F switches, CPU load, GPU load, memory, disk
  temperature, cooler connection state and helper errors.
- **Keyboard**: CPU, GPU, °C and °F are reachable without the mouse (direct
  number keys or arrow/Tab focus plus Enter/Space), and the popup can be
  opened by a hotkey via `omarchy-shell shell toggle danidanz.ocypus-digital`.
- **Cooler**: sends the vendor's YCC temperature frame padded to the full
  64-byte HID report once per second to the A40's display interface
  (`1A2C:434D`, usage page `0xFF01`), and resets the cooler's USB interface
  automatically if the kernel reports a stalled control endpoint.
- **Sensors**: CPU (`k10temp`/`zenpower`/`coretemp`), GPU (`amdgpu`,
  `nouveau`, NVIDIA via `nvidia-smi`), memory and NVMe temperatures, all read
  from `/proc` and `/sys`.
- **No root**: the helper runs as your user and only needs access to the
  cooler's `/dev/hidrawN` node and USB device node, granted by one udev rule.

## Supported hardware

- **Tested:** Ocypus iota A40 only, the cooler with USB ID `1A2C:434D` and
  display interface usage page `0xFF01`.
- **Other Ocypus models** that the vendor Electron app lists (Iota A62, Iota
  L24, Iota L36 BK, Iota C70 ARGB, Iota C50 Cruve ARGB Digital, Delta C40
  Digital, Delta L36 Elite ARGB Digital) are not supported yet. They may use
  a different USB ID, a different display protocol, or both. The vendor app
  contains several frame formats, so do not assume they work with this
  helper. Packet captures or pull requests from owners of those coolers are
  welcome.
- This is a community project, not affiliated with or endorsed by Ocypus.

## Requirements

- Omarchy with the Quickshell shell (the `qs.Ui` widget kit), on Linux x86_64.
- The repository ships a stripped prebuilt helper (`bin/ocypusd`), so the
  standard install needs no Rust toolchain. Rust (`cargo`) is only needed to
  rebuild the helper from `backend/` or use the from-source installer.
- An Ocypus iota A40 for the LCD part. Without one, everything except the
  cooler output still works.

## Install

Use Omarchy's standard plugin install:

```bash
omarchy plugin add https://github.com/danidanz/omarchy-ocypus-digital.git --enable
```

Omarchy clones the repository to
`~/.config/omarchy/plugins/danidanz.ocypus-digital`, validates the manifest,
enables the widget and puts it on the bar (the manifest's default section is
`right`). Because `bin/ocypusd` is included in the repository, this needs no
build step and no `sudo`. Add `--yes` to skip the confirmation and bar-section
prompts. If you added it without `--enable`, enable it later with:

```bash
omarchy plugin enable danidanz.ocypus-digital --section right
```

If you previously installed a plain copy with `./scripts/install.sh`, remove
it first (`./scripts/install.sh --uninstall`) so the plugin folder is free for
the git-managed install. The shell picks up third-party plugins automatically;
no logout is needed. When updating files of a plugin that is already loaded,
run `omarchy restart shell` if the bar still shows the previous version: the
running shell can keep an already-compiled QML component cached until it
restarts.

### Update

```bash
omarchy plugin update danidanz.ocypus-digital
```

This fast-forwards the git-managed plugin folder and reloads the plugin. When
a newer helper starts while an older `ocypusd` is still serving, the new binary
asks the old instance to shut down and takes over the socket.

### udev rule for the cooler

`/dev/hidraw*` and `/dev/bus/usb/*/*` are root-owned by default. Install the
shipped rule once so your user can write to the A40 and let the helper reset a
stalled USB interface:

```bash
sudo install -m 644 ~/.config/omarchy/plugins/danidanz.ocypus-digital/scripts/udev/70-ocypus-iota-a40.rules /etc/udev/rules.d/
sudo udevadm control --reload
sudo udevadm trigger --subsystem-match=hidraw --subsystem-match=usb
```

The rule matches `idVendor=1a2c`, `idProduct=434d` and tags both device nodes
with `uaccess`, which grants the active seat user read/write access. Replug
the cooler (or re-run the trigger) after installing the rule. If the widget
says "permission denied opening /dev/hidrawN", the rule is not active yet.

### From a source checkout

For local development or a custom build, the repository also keeps a
from-source installer:

```bash
./scripts/install.sh
```

It builds `ocypusd` in release mode (requires Rust/cargo), stages the plugin
files and binary next to `~/.config/omarchy/plugins/danidanz.ocypus-digital/` as a
plain folder, requires `omarchy plugin validate` to pass on the staged copy
first, and stops any helper from an older install only after validation passes.
It refuses to replace or remove any git-managed checkout, including clones,
linked worktrees and separate git directories installed with
`omarchy plugin add`. It never uses `sudo`. This is not a git-managed plugin,
so use `omarchy plugin add` for
normal installation and `omarchy plugin update` for updates. Enable the widget
on the bar after a plain-copy install with:

```bash
omarchy plugin enable danidanz.ocypus-digital --section right
```

To rebuild the committed helper after backend changes, run
`./scripts/build-release.sh`.

## Use

- **Click** the bar widget to open or close the popup.
- **Right-click** toggles °C/°F. **Middle-click** toggles CPU/GPU.
- The **CPU / GPU** and **°C / °F** buttons in the popup do the same.
- The widget mirrors the number that is sent to the LCD: temperatures are
  converted with `(9/5)C + 32` for Fahrenheit and floored, clamped to
  `0..999`, exactly like the vendor app.

### Keyboard shortcuts

The popup takes keyboard focus as soon as it opens, whether opened by click
or by hotkey. The four buttons are one focus ring: focused controls show an
outline, active controls stay filled.

| Key | Action |
| --- | --- |
| `1` | Select **CPU** target (applies immediately) |
| `2` | Select **GPU** target (applies immediately) |
| `3` | Select **°C** unit (applies immediately) |
| `4` | Select **°F** unit (applies immediately) |
| `←` / `→` or `h` / `l` | Move focus between CPU, GPU, °C, °F |
| `↑` / `↓` or `k` / `j` | Move focus along the same button row |
| `Tab` / `Shift+Tab` | Move focus to next / previous button (wraps) |
| `Enter` or `Space` | Apply the focused button |
| `Esc` | Close the popup (clicking outside also closes) |

A short reminder of these keys is printed at the bottom of the popup.

#### Opening it from a key

The widget implements Omarchy's bar-widget panel contract, so the shell IPC
can summon, hide and toggle it:

```bash
omarchy-shell shell toggle danidanz.ocypus-digital
omarchy-shell shell summon danidanz.ocypus-digital
omarchy-shell shell hide danidanz.ocypus-digital
```

Bind that command to taste in `~/.config/hypr/bindings.conf`, for example:

```ini
bindd = SUPER ALT, O, Ocypus Digital, exec, omarchy-shell shell toggle danidanz.ocypus-digital
```

Then `Super+Alt+O` opens the popup with focus on the buttons; `1`–`4` pick
directly, or arrows/Tab + Enter/Space, and `Esc` closes it.

Settings live in the Omarchy bar settings UI (or `omarchy bar set`):

| Key | Default | Meaning |
| --- | --- | --- |
| `showLabel` | `true` | Show the temperature text next to the glyph. |
| `hideWhenDisconnected` | `false` | Hide the widget on the bar when no cooler is attached. |
| `daemonPath` | `""` | Custom path to `ocypusd`; empty uses `bin/ocypusd` in the plugin folder. |

Unit and target are persisted by the helper in
`$XDG_CONFIG_HOME/ocypus-digital-plugin/config.json` (normally
`~/.config/ocypus-digital-plugin/config.json`):

```json
{
  "unit": "celsius",
  "target": "cpu",
  "cpu_sensor": null,
  "gpu_sensor": null
}
```

## How it works

```
┌──────────────────────── Omarchy shell (Quickshell) ────────────────────────┐
│ BarWidget.qml  ──  BarIconButton ("󰔏 65°C") + KeyboardPanel (readings/keys) │
│      │  Process: spawns if missing          ▲ 1 Hz NDJSON state            │
│      └──────────────────────────────┐       │                              │
└─────────────────────────────────────┼───────┼──────────────────────────────┘
                                      ▼       │
             $XDG_RUNTIME_DIR/ocypus-digital-plugin/daemon.sock
                                      │       │
                              ┌───────┴───────┴───────┐
                              │        ocypusd        │
                              │  /proc + /sys sampler │──► /dev/hidraw2 (A40 LCD)
                              │  config.json store    │     07 FF FF d d d @ 1 Hz
                              └───────────────────────┘
```

- `ocypusd` samples sensors once per second, sends the display frame, and
  broadcasts a `{"type":"state",...}` line to every connected socket client.
  It also accepts small JSON commands (`get`, `ping`, `set_unit`,
  `set_target`, `set_sensor`, `toggle_unit`, `toggle_target`). Connections are
  bounded (16 clients max, 4096-byte command lines, 16-line outgoing queue,
  2 s write deadline), so a stuck local client cannot stall the sensor loop.
- The widget starts the helper on load, watches the connection health every
  500 ms, rebuilds the socket when the stream stalls, and re-spawns the helper
  if it exits.
- The helper is single-instance (a second launch pings the existing socket and
  exits) and exits on its own about two minutes after the last client
  disconnects.
- No cooler attached is a normal state: the helper retries every two seconds,
  reports `connected: false`, and the widget keeps showing system data.
- If writing to the cooler fails with `Broken pipe`, the helper asks the kernel
  to reset the cooler's USB device (once per 15 seconds) and reconnects
  automatically, without needing a reboot or root.

More detail, including the frame format and IPC schema, is in
[docs/DESIGN.md](docs/DESIGN.md).

## Cooler protocol

The A40 presents a composite USB HID device with keyboard IDs `1A2C:434D`; the
display interface has usage page `0xFF01` (65281). The helper only ever opens
that interface, write-only, and sends one report per second. The report ID is
`07`, the payload starts with `FF FF <hundreds> <tens> <ones>`, and the rest
is zero-padded to the 63-byte payload the report descriptor declares (64 bytes
including the report ID).

```
07 FF FF <hundreds> <tens> <ones> 00 ... 00
```

The last three digit bytes are the decimal digits of the integer temperature. Known
good frames: `07ffff000301` (31 °C), `07ffff000807` (87 °F), `07ffff000000`
(0 °C). With no sensor reading the helper sends zero, like the vendor app.

## Development

```bash
./scripts/build-release.sh                               # native dev build of bin/ocypusd
./scripts/verify-release.sh                              # pinned-container binary verification
cargo test --release --manifest-path backend/Cargo.toml  # frame + parser unit tests
python3 tests/test_ipc.py bin/ocypusd                    # daemon socket integration test
omarchy plugin validate .
omarchy agent look plugin . --out /tmp/ocypus.png
```

The committed `bin/ocypusd` build environment, checksum, and verification
steps are documented in [docs/RELEASE.md](docs/RELEASE.md).

`tests/test_ipc.py` runs the release binary with throwaway `XDG_CONFIG_HOME`
and `XDG_RUNTIME_DIR` directories and never touches real settings.

Repository layout:

```
manifest.json              Omarchy plugin manifest (id danidanz.ocypus-digital)
BarWidget.qml              bar button + KeyboardPanel, thin socket client
i18n/en.json               translatable strings
bin/ocypusd                prebuilt stripped x86_64 helper (used by omarchy plugin add)
bin/ocypusd.sha256         checksum of the committed helper
backend/                   Rust crate `ocypusd`
  src/main.rs              daemon loop, socket server, commands, signal handling
  src/sensors.rs           /proc + /sys + nvidia-smi sensor collection
  src/hid.rs               A40 discovery, frame encoding, reconnect
  src/config.rs            config.json load/save and XDG paths
scripts/build-release.sh   native rebuild + strip of bin/ocypusd from backend/
scripts/verify-release.sh  pinned-container rebuild + byte-for-byte verification
scripts/install.sh         from-source build + validated staged plain-copy install
scripts/udev/              udev rule for the cooler's hidraw node
tests/test_ipc.py          end-to-end socket protocol test
docs/DESIGN.md             protocol, IPC schema, design decisions
docs/RELEASE.md            helper build environment, checksum and verification steps
CONTRIBUTING.md            how to report bugs, test and contribute
```

See [CONTRIBUTING.md](CONTRIBUTING.md) for the development workflow, test
commands and guidelines for adding another cooler model. AI coding agents can
start with [AGENTS.md](AGENTS.md).

## Uninstall

With the standard install:

```bash
omarchy plugin remove danidanz.ocypus-digital
```

That disables the plugin, removes the widget from the bar layout and deletes
`~/.config/omarchy/plugins/danidanz.ocypus-digital`. For a plain copy made with
`./scripts/install.sh`, use `./scripts/install.sh --uninstall` instead; it
stops the helper, deletes the plain folder and removes the widget from the bar
layout in `~/.config/omarchy/shell.json` (it refuses to remove a git-managed
checkout). The helper exits after the widget
disconnects; `pkill -x ocypusd` stops it immediately if needed. Optional
leftovers:

```bash
rm -rf ~/.config/ocypus-digital-plugin                          # saved settings
sudo rm /etc/udev/rules.d/70-ocypus-iota-a40.rules              # if unused
```

## Limitations

- Only the Ocypus iota A40 is supported and tested (see
  [Supported hardware](#supported-hardware)); other Ocypus models are
  unverified.
- Only the temperature report of the vendor app is implemented; RGB lighting,
  fan curves and LCD images/orientation are not.
- One cooler per machine. The helper does not read back anything from the
  LCD; the protocol used here is write-only, as in the vendor app.
- `GPU load` shows `--` when the driver exposes no `gpu_busy_percent` and
  `nvidia-smi` is unavailable (for example some AMD APUs).
- Hot-plugging a cooler mid-run is handled by the reconnect loop but has only
  been exercised at the code level; the real-hardware run covered a cooler
  that was present before start.

## License

MIT, see [LICENSE](LICENSE).
