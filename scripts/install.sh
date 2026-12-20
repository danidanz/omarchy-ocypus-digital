#!/usr/bin/env bash
# Build ocypusd from this checkout and install the Ocypus Digital bar widget
# into the current user's Omarchy plugins folder. No root, no network.
#
# This is the local from-source path; normal installs use Omarchy's plugin
# manager instead (the repo ships a prebuilt bin/ocypusd):
#   omarchy plugin add https://github.com/danidanz/omarchy-ocypus-digital.git --enable
#
#   ./scripts/install.sh            build and install/update the plugin as a plain copy
#   ./scripts/install.sh --uninstall remove the plugin (and its helper)
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
PLUGIN_ID="danidanz.ocypus-digital"
PLUGIN_DIR="${OMARCHY_PLUGIN_DIR:-$HOME/.config/omarchy/plugins/$PLUGIN_ID}"
RULE_SRC="$ROOT/scripts/udev/70-ocypus-iota-a40.rules"
RULE_DST="/etc/udev/rules.d/70-ocypus-iota-a40.rules"
BIN_NAME="ocypusd"

# Stop helpers launched from THIS plugin folder (and only those). Matching by
# /proc/PID/exe avoids pkill -f hitting unrelated processes that merely mention
# the path on their command line. After an upgrade the old binary shows up as
# "... (deleted)", which the suffix strip handles.
stop_helpers() {
  local pid exe
  for pid in $(pgrep -x "$BIN_NAME" 2>/dev/null || true); do
    exe="$(readlink "/proc/$pid/exe" 2>/dev/null || true)"
    exe="${exe% (deleted)}"
    if [ "$exe" = "$PLUGIN_DIR/bin/$BIN_NAME" ]; then
      kill "$pid" 2>/dev/null || true
    fi
  done
}

if [ "${1:-}" = "--uninstall" ]; then
  # Stop the helper first so it does not get respawned mid-removal.
  stop_helpers
  rm -rf "$PLUGIN_DIR"
  echo "removed $PLUGIN_DIR"

  # Take the widget off the bar through Omarchy's own config helper. Only
  # touches shell.json when the widget is actually in the layout.
  SHELL_CONFIG="${XDG_CONFIG_HOME:-$HOME/.config}/omarchy/shell.json"
  if command -v jq >/dev/null && [ -f /usr/share/omarchy/bin/omarchy-shell-config ] && [ -f "$SHELL_CONFIG" ]; then
    if jq -e --arg id "$PLUGIN_ID" '[.bar.layout[]? | .[]? | select(.id == $id)] | length > 0' "$SHELL_CONFIG" >/dev/null 2>&1; then
      # shellcheck disable=SC1091
      source /usr/share/omarchy/bin/omarchy-shell-config
      commit "$NORMALIZE | if (.bar | type) == \"object\" then .bar.layout |= with_entries(.value |= map(select(.id != \$id))) else . end" --arg id "$PLUGIN_ID" \
        && echo "removed $PLUGIN_ID from the bar layout"
    fi
  fi

  echo "settings were kept in ${XDG_CONFIG_HOME:-$HOME/.config}/ocypus-digital-plugin (delete it to reset)"
  echo "the udev rule (if installed) stays: $RULE_DST"
  exit 0
fi

command -v cargo >/dev/null || { echo "install.sh: cargo is required to build ocypusd" >&2; exit 1; }

if [ -d "$PLUGIN_DIR/.git" ]; then
  echo "install.sh: note: replacing the git-managed plugin in $PLUGIN_DIR with a plain copy." >&2
  echo "install.sh: standard updates use: omarchy plugin update danidanz.ocypus-digital" >&2
fi

echo "building ocypusd (release)..."
cargo build --release --locked --manifest-path "$ROOT/backend/Cargo.toml"

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
mkdir -p "$TMP/i18n" "$TMP/bin" "$TMP/scripts/udev"
cp "$ROOT/manifest.json" "$ROOT/BarWidget.qml" "$TMP/"
cp "$ROOT"/i18n/*.json "$TMP/i18n/"
cp "$ROOT/scripts/udev/70-ocypus-iota-a40.rules" "$TMP/scripts/udev/"
cp "$ROOT/backend/target/release/$BIN_NAME" "$TMP/bin/$BIN_NAME"
chmod 755 "$TMP/bin/$BIN_NAME"

mkdir -p "$(dirname "$PLUGIN_DIR")"
rm -rf "$PLUGIN_DIR"
cp -r "$TMP" "$PLUGIN_DIR"

if command -v omarchy >/dev/null && [ -x "$(command -v omarchy)" ]; then
  omarchy plugin validate "$PLUGIN_DIR" || { echo "install.sh: plugin validation failed" >&2; exit 1; }
fi

# Stop a helper left over from a previous install so the reloaded widget
# starts the freshly built binary (it respawns within a second).
stop_helpers

echo "installed plugin : $PLUGIN_DIR"
if [ -d "$HOME/.config/omarchy" ] && command -v omarchy >/dev/null; then
  echo
  echo "Put it on the bar:"
  echo "  omarchy bar put $PLUGIN_ID --section right"
fi
echo
if [ -f "$RULE_DST" ]; then
  echo "udev rule already present: $RULE_DST"
else
  echo "For the cooler display, install the udev rule once (asks for sudo):"
  echo "  sudo install -m 644 \"$RULE_SRC\" \"$RULE_DST\""
  echo "  sudo udevadm control --reload && sudo udevadm trigger --subsystem-match=hidraw --subsystem-match=usb"
fi
