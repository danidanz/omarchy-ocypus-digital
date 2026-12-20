# Design

## Goals

- Bring the Ocypus iota A40's round LCD temperature display and system
  readings into the Omarchy bar as a native plugin, in the same visual
  language as the built-in widgets (`qs.Ui` kit, `KeyboardPanel`,
  `PanelKeyCatcher`, `ButtonGroup`, theme tokens, translations), fully
  operable from the keyboard.
- Keep the proven behaviour of the vendor app and the Electron port: the same
  display target selection (CPU or GPU), the same °C/°F conversion, and the
  same YCC display frame at a 1 Hz cadence.
- No root daemon, no Electron runtime, no Python/Node needed at runtime. One
  small statically linked Rust helper started on demand by the widget.

Non-goals: RGB control, fan curves, LCD images/orientation, reading state back
from the cooler (the protocol used is write-only), and multiple coolers.

## Components

| Piece | Language | Role |
| --- | --- | --- |
| `manifest.json` | JSON | Omarchy plugin manifest, id `danidanz.ocypus-digital`, one `bar-widget` kind. |
| `BarWidget.qml` | QML | Thin client: `BarIconButton` + `KeyboardPanel`/`PanelKeyCatcher`. Spawns the helper, keeps a socket open, renders state, forwards commands, implements the bar panel contract (`open`/`close`/`opened`) and the keyboard cursor. |
| `backend/` (`ocypusd`) | Rust | Sensor sampler, A40 HID sender, config store, Unix-socket server. |
| `bin/ocypusd` | ELF | Prebuilt stripped Linux x86_64 release helper committed so `omarchy plugin add <git-url> --enable` works with no build step. Checksum in `bin/ocypusd.sha256`. |
| `scripts/build-release.sh` | bash | Builds `backend/` in release mode with local paths remapped and writes stripped `bin/ocypusd`. |
| `scripts/verify-release.sh` | bash | Rebuilds `bin/ocypusd` from source in a pinned Arch Linux container and compares it byte-for-byte with the committed binary; `--update` regenerates it. |
| `scripts/install.sh` | bash | From-source release build + validated staged plain-copy install into `~/.config/omarchy/plugins/<id>`, preserving git-managed checkouts including worktrees and separate git dirs, upgrade/uninstall handling. |
| `scripts/udev/70-ocypus-iota-a40.rules` | udev | `uaccess` on the A40's hidraw nodes. |

Why a separate helper instead of pure QML? Quickshell/QML has no hidraw
access, and spawning `cat`/`sh` per frame would be fragile. A single Rust
process keeps the 1 s sampling loop, the device handle, config persistence
and the widget link in one place. Because it talks over a socket, a helper
crash or upgrade never takes the bar down: the widget rebuilds the connection
and respawns the helper.

Why Rust? Memory-safe parsing of `/sys` and JSON, no runtime deps, a single
~850 KB stripped binary, and the frame encoder can be unit-tested against the
vendor's captured frames.

Installation: Omarchy's `omarchy plugin add` clones the repo, validates
`manifest.json`, copies it to `~/.config/omarchy/plugins/<id>` and enables it,
but does not run build scripts. That is why the stripped prebuilt
`bin/ocypusd` is committed alongside `backend/`; `scripts/install.sh` remains
the from-source/development path and refuses to replace or remove a
git-managed checkout. The udev rule is a separate one-time `sudo` step because
the helper itself never runs as root. The committed helper has a pinned
container build and byte-for-byte rebuild check in `scripts/verify-release.sh`;
details are in `docs/RELEASE.md`.

## Data flow

```
widget load ──► Process: ocypusd (if not running)
     │
     ├── Socket connect  $XDG_RUNTIME_DIR/ocypus-digital-plugin/daemon.sock
     │        ▲ on connect: daemon writes current state immediately
     │        ▲ then once per second: {"type":"state",...}\n  (and on every change)
     │        │
     │        └─ commands: {"cmd":"set_unit","value":"fahrenheit"}\n ...
     │
ocypusd loop (1 Hz)
     ├─ Collector: /proc + /sys (+ nvidia-smi fallback) ──► Snapshot
     ├─ pick target sensor (CPU or GPU) ──► display_temp_c
     ├─ A40::tick(display_temp_c, unit) ──► 64-byte report to /dev/hidrawN
     └─ update shared state, broadcast to all clients
```

### Sensor collection (`backend/src/sensors.rs`)

| Data | Source |
| --- | --- |
| CPU temperature | hwmon chips matching `k10temp`, `zenpower`, `coretemp`, `cpu_thermal`, `soc_thermal`, `cpu`. Ranked `Tctl`/`Tdie`/`Package` first, then cores. |
| CPU load | delta of idle and total jiffies from the aggregate `cpu` line in `/proc/stat` between 1 s ticks. |
| CPU frequency | `cpufreq/scaling_cur_freq`, falling back to `/proc/cpuinfo`. |
| GPU model | first DRM `cardN` (PCI id via `lspci`, or `uevent`). |
| GPU temperature | hwmon `amdgpu`/`nouveau`/`radeon`, ranked `edge` first; if none and the card is NVIDIA (vendor `0x10de`), `nvidia-smi --query-gpu=name,temperature.gpu,utilization.gpu,clocks.gr`. |
| GPU load/frequency | `gpu_busy_percent` and `pp_dpm_sclk`, or `nvidia-smi` utilization/clock. Missing values stay `null` and render as `--`. |
| Memory | `MemTotal` and `MemAvailable` from `/proc/meminfo`. |
| Disks | block devices from `/sys/block` with `nvme` (or `drivetemp`/`sata`) hwmon temperatures; NVMe controllers matched by device symlink. |

The NVIDIA fallback is disabled for the rest of the process lifetime after
the first `nvidia-smi` failure, so a missing tool costs one spawn, not one
per second.

### Cooler protocol (`backend/src/hid.rs`)

The A40 enumerates as a composite HID device with SEMICO keyboard IDs
`1A2C:434D`. Only the interface with usage page `0xFF01` (65281) is the
display; the helper ignores every other interface of the same device so
keyboard/consumer reports are never touched.

Every second the display expects a report (the vendor's YCC picture write with
three BCD-like digit bytes). The logical frame is 6 bytes:

```
byte 0   0x07  (report ID)
byte 1   0xFF
byte 2   0xFF
byte 3   hundreds digit of displayed value
byte 4   tens digit
byte 5   ones digit
```

The report descriptor declares report ID 7 with a 63-byte payload, so the
helper zero-pads the frame to 64 bytes and sends that full report each tick.

Displayed value:

- Celsius: `floor(temp_c)`
- Fahrenheit: `floor((9/5) * temp_c + 32)`
- Clamped to `0..999`. No reading sends `0`.

Golden vectors (unit-tested):

| Temp | Unit | Frame |
| --- | --- | --- |
| 31.0 °C | celsius | `07ffff000301` |
| 31.0 °C | fahrenheit | `07ffff000807` |
| 0.0 °C | celsius | `07ffff000000` |
| 100.0 °C | celsius | `07ffff010000` |

The device node is opened write-only (`O_WRONLY`) at its `/dev/hidrawN` path
and full reports are written directly, based on the frames verified on real
hardware in the Electron port. If the node cannot be opened (`EACCES`), the
helper reports a human-readable hint pointing at the udev rule; the widget
shows it in the popup. If a write fails, the handle is dropped and discovery
retries every 2 s. On `EPIPE` (a stalled control endpoint), the helper also
issues `USBDEVFS_RESET` on the cooler's USB device node, at most once per 15
seconds, and reconnects after re-enumeration. The udev rule grants `uaccess` on
that USB device node as well as the hidraw node so the reset needs no root.

### IPC protocol (`backend/src/main.rs`)

Socket: `$XDG_RUNTIME_DIR/ocypus-digital-plugin/daemon.sock`; if
`XDG_RUNTIME_DIR` is unset, `$XDG_CONFIG_HOME/ocypus-digital-plugin/daemon.sock`.
Transport: newline-delimited JSON, server pushes, client sends commands.

State message:

```json
{
  "type": "state",
  "version": "0.2.0",
  "unit": "celsius",
  "target": "cpu",
  "cpu_sensor": null,
  "gpu_sensor": null,
  "cpu_sensor_active": "Tctl",
  "gpu_sensor_active": "edge",
  "display_temp_c": 64.9,
  "display_temp_value": 64,
  "display_unit": "C",
  "cpu": { "model": "...", "temp_c": 64.9, "load_pct": 17.2, "freq_mhz": 3800.0, "sensors": [{"name": "Tctl", "temp_c": 64.9}] },
  "gpu": { "model": "...", "temp_c": 64.0, "load_pct": null, "freq_mhz": 281.0, "sensors": [{"name": "edge", "temp_c": 64.0}] },
  "memory": { "total_gb": 30.9, "used_pct": 42.1 },
  "disks": [{ "name": "ADATA SX6000PNP", "dev": "nvme0n1", "temp_c": 48.9 }],
  "cooler": { "connected": false, "path": null, "usage_page": null, "error": null, "writes": 0, "last_frame": null, "last_sent_temp_c": null },
  "timestamp_ms": 1797752606848
}
```

Commands (one JSON object per line):

| Command | Effect |
| --- | --- |
| `{"cmd":"get"}` | Reply with the current state to this client. |
| `{"cmd":"ping"}` | Reply `{"type":"pong","version":"..."}`. |
| `{"cmd":"shutdown"}` | Reply `{"type":"ok"}` and exit cleanly (used by a new helper taking over from an older version). |
| `{"cmd":"set_unit","value":"celsius"\|"fahrenheit"}` | Switch display unit, save config, broadcast. |
| `{"cmd":"set_target","value":"cpu"\|"gpu"}` | Switch what the LCD shows, save config, broadcast. |
| `{"cmd":"toggle_unit"}` / `{"cmd":"toggle_target"}` | Flip and save. |
| `{"cmd":"set_sensor","target":"cpu"\|"gpu","sensor":"Tctl"\|""}` | Optional manual hwmon label override (empty clears). Unknown labels fall back to the automatic pick. |

Unknown commands or values answer `{"type":"error","message":"..."}` to the
requesting client only; the connection stays open. Malformed JSON does the
same. Config is written atomically (`config.json.tmp` then rename).

Resource limits: the socket node is created mode `0600`, and at most 16
clients are served at once (excess connections are closed immediately). Each
client gets a bounded 16-line outgoing queue with non-blocking sends; a client
whose queue is full, or whose write stalls for 2 seconds, is disconnected so
it cannot slow the 1 Hz sensor and cooler loop. Command lines are capped at
4096 bytes, and an overlong line closes that connection. When either the
reader or writer thread exits it shuts the socket down, waking the other
thread so the client slot and threads are reclaimed promptly.

Lifecycle:

- **Single instance and version handoff**: on start, if the socket accepts a
  connection, the new process sends a ping and reads the pong version. If the
  version matches, it logs "another instance is already serving" and exits 0.
  If the version differs (for example after `omarchy plugin update` replaced
  `bin/ocypusd` while the old helper was still running), it sends
  `{"cmd":"shutdown"}`, waits up to 3 s for the old socket to go away, and then
  binds its own socket. If the old helper does not exit in time, the new one
  logs that and exits 0 so two helpers never write the cooler at once.
  `--once` prints a JSON snapshot (config, socket path, cooler probe, sensor
  snapshot) and exits without binding the socket; `--version` and `--help` are
  also supported.
- **Idle exit**: exits when it never had a client for 60 s, or 120 s after the
  last client disconnected. While the widget is on the bar, its socket stays
  connected so the helper stays alive.
- **Signals**: SIGTERM/SIGINT set an atomic flag; the main loop wakes within
  50 ms, removes the socket file and exits 0.

### Widget (`BarWidget.qml`)

- Settings: `showLabel`, `hideWhenDisconnected`, `daemonPath` (manifest
  schema, read with `setting(key, default)`).
- `Process` spawns the helper on load and from the 500 ms watchdog, throttled
  to at most one start every 3 s. With `daemonPath` empty it runs
  `<pluginDir>/bin/ocypusd`, which is either the committed prebuilt helper from
  `omarchy plugin add` or the locally built copy installed by
  `scripts/install.sh`.
- `Socket` lives inside a `Loader`. A Quickshell `Socket` whose peer dies
  cannot be revived by toggling its properties, so on disconnect (or 5 s
  without a state message) the watchdog deactivates the Loader, re-activates
  it 150 ms later and reconnects. `SplitParser` splits NDJSON lines.
- Clicks: left toggles the popup; right sends `toggle_unit`; middle sends
  `toggle_target`.
- Unit/target buttons send `set_unit`/`set_target`; the UI updates on the
  broadcast that follows.
- Popup: a `KeyboardPanel` (layer-shell, takes keyboard focus while open,
  closes on Esc or an outside click) containing a `PanelKeyCatcher` wrapper.
  Unlike `PopupCard`, which is an xdg-popup and does not reliably receive
  keyboard focus, `KeyboardPanel` is the kit's keyboard-driven card and morphs
  between Omarchy's keyboard panels.
- Keyboard model: one integer `cursorIndex` (0 CPU, 1 GPU, 2 °C, 3 °F)
  drives the `cursorIndex` property of the two `ButtonGroup`s. `1`–`4` set
  the cursor and apply that button immediately; Left/Right (`h`/`l`) and
  Up/Down (`j`/`k`) step the cursor; Tab/Shift+Tab wrap; Enter/Space apply
  the focused control; Esc closes. On open, the cursor lands on the current
  target/unit pair. Hovering a button moves the same cursor so pointer and
  keyboard never show two different focuses.
- `open()`, `close()`, `toggle()`, `opened`, `popoutSwitchClosing` and
  `closeForPopoutSwitch()` on the widget root satisfy `Bar.findPanelWidget`,
  so `omarchy-shell shell summon|hide|toggle danidanz.ocypus-digital` works
  and can be bound to a Hyprland key. The popup prints a short key hint from
  `i18n/en.json` (`keys.hint`).
- Gotcha: when updating the plugin files of an already-loaded widget, the
  running shell can keep the old compiled component cached even though the
  helper is respawned; `omarchy restart shell` loads the new QML.
- The bar label, hero number, secondary temperature and disk temperature all
  use the same floor-and-clamp maths as `ocypusd`, so the widget shows exactly
  the integer the LCD receives.
- `TextFormat: Text.PlainText` is set on every `Text`; strings come from
  `Commons.Translations` with `i18n/en.json`.

### Config (`backend/src/config.rs`)

`$XDG_CONFIG_HOME/ocypus-digital-plugin/config.json`, defaults
`unit=celsius`, `target=cpu`, no sensor overrides. Invalid values from disk
are sanitised back to defaults on load.

## Security and robustness notes

- The helper never needs root. The udev rule uses `uaccess` + `MODE=0660`
  rather than world-writable permissions.
- Only the `usage_page == 0xFF01` interface is opened, and only for writing.
- No shell is involved in the helper path; `daemonPath` is executed directly
  as a single program with no arguments.
- `/proc` and `/sys` reads and `nvidia-smi` output are parsed defensively;
  missing files or fields become `null`/`None` rather than errors.
- The socket lives in the user's runtime directory and is explicitly mode
  `0600`. Commands only change the unit, target and sensor override.
- The IPC server is hardened against a misbehaving local client: capped client
  count, bounded per-client output queue with non-blocking sends, 2 s write
  deadline, 4096-byte command line cap, and socket shutdown on thread exit.
- Install refuses to leave symlinks in the plugin folder (copies files), as
  `omarchy plugin validate` requires. `scripts/install.sh` requires
  `omarchy plugin validate` on a staged replacement before switching folders
  and refuses to replace or remove any git-managed plugin checkout (clone,
  linked worktree or separate git directory).

## Verification (2026-12-20)

| Check | Result |
| --- | --- |
| `cargo test --release` | 12 tests pass: vendor frame vectors, floor/clamp, BCD split, CPU load maths, rounding, nvidia-smi parsing, and bounded command-line reader limits. |
| `python3 tests/test_ipc.py bin/ocypusd` | Passes: first snapshot, ping, set_unit/target persistence, toggles, sensor override, error replies, 1 Hz stream, single instance, socket mode `0600`, oversized line closed, slow reader dropped, client cap enforced with slots released, clean SIGTERM with socket removal, and takeover from an older-version instance via the shutdown command. |
| `ocypusd --once` on the development laptop (AMD iGPU, no cooler) | CPU `Tctl` 63.1 °C, GPU `edge` 63.0 °C, memory 42 %, NVMe 48.9 °C; `cooler.connected=false`. |
| Standard install on the development laptop (`73f6196`) | Removed the old plain copy and ran `omarchy plugin add https://github.com/danidanz/omarchy-ocypus-digital.git --enable --yes`: cloned the repo to `~/.config/omarchy/plugins/danidanz.ocypus-digital`, validation passed, widget enabled with one bar layout entry, committed `bin/ocypusd` 0.2.0 launched and served live state over the socket without a build step. |
| Standard install on caturra with a real iota A40 (`7f67a75`) | Removed the old plain copy and ran `omarchy plugin add https://github.com/danidanz/omarchy-ocypus-digital.git --enable --yes`: validation passed, widget enabled with one bar layout entry, committed `bin/ocypusd` 0.2.0 opened `/dev/hidraw2` (usage page 65281), wrote two frames in 2.2 seconds with no error, and `last_frame` matched the displayed 31 °C reading (`07ffff000301`). |
| Live Omarchy shell on the development laptop | `omarchy plugin validate` passes; widget placed on the right bar section, shows the live temperature; popup opens with hero reading, CPU/GPU and °C/°F buttons, stats, footer. Buttons tested by mouse: °C to °F and CPU to GPU updated state, LCD value (147 °F / 149 °F) and `config.json`. Killing `ocypusd` with `kill -9` made the widget respawn it and resume readings within 4 s. Reinstall replaced the running helper with the new binary. Uninstall (against a copied test folder) removed the plugin folder and its bar layout entry, leaving `shell.json` otherwise unchanged. |
| Real iota A40 on a second desktop (Ryzen + RTX 4060) | Helper discovered the display hidraw node (`usagePage=65281`) as an unprivileged user; daemon wrote frames at 1 Hz. 30.8 °C CPU → `07ffff000300`; switched to °F → 30.6 °C = 87 °F → `07ffff000807` (matches the vendor-validated vector). GPU target read 38.2 °C from `nvidia-smi` on the RTX 4060. The test binary ran from a temporary directory and was removed afterwards. The finished plugin was then installed on that machine, placed in the right bar section and verified live: daemon attached to the A40's hidraw node, 31–32 °C → `07ffff000301`/`07ffff000302`, 32.3 °C → 90 °F `07ffff000900`, GPU 38.2 °C → 100 °F `07ffff010000`; bar screenshots showed `31°C` and `100°F` mirroring the LCD. Settings reset to CPU / °C afterwards. |
| Keyboard and hotkey on the live Omarchy shell (development laptop) | After reloading the shell with the updated QML, `omarchy-shell shell toggle danidanz.ocypus-digital` opened the popup (`omarchy-keyboard-panel` layer present) and a second toggle closed it. With the popup opened by hotkey: `1` switched target to CPU, `3` switched unit to °C, Left moved the focus outline to GPU, Enter applied GPU, Tab Tab + Space applied °F, and Esc closed the panel. Opened by mouse click the popup also took focus: `1` and `3` applied CPU and °C. Icons/theme tokens/visible focus ring and the key hint line checked in screenshots; config ended at CPU / °C. |

Not exercised on real hardware: unplugging/replugging the cooler while the
daemon runs, the `EACCES` hint path, and multiple GPUs.
