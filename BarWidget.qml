import QtQuick
import Quickshell
import Quickshell.Io
import qs.Commons
import qs.Commons as Commons
import qs.Ui

// Ocypus Digital bar widget for Omarchy.
//
// The widget is a thin client: a small Rust helper (ocypusd) samples Linux
// sensors, talks to the Ocypus iota A40 over hidraw, and serves state plus a
// tiny command protocol over a Unix socket. This file only renders state and
// forwards clicks, so a helper crash or a missing cooler never takes the bar
// down with it.
BarWidget {
  id: root
  moduleName: "danidanz.ocypus-digital"

  // ---------- plugin settings (manifest schema) ----------
  readonly property bool showLabel: setting("showLabel", true) !== false
  readonly property bool hideWhenDisconnected: setting("hideWhenDisconnected", false) === true
  readonly property string configuredDaemon: String(setting("daemonPath", "") || "").trim()
  readonly property string pluginDir: decodeURIComponent(
    String(Qt.resolvedUrl(".")).replace(/^file:\/\//, "").replace(/\/+$/, "")
  )
  readonly property string daemonBinary: configuredDaemon !== ""
    ? configuredDaemon
    : root.pluginDir + "/bin/ocypusd"

  // ---------- daemon link ----------
  property var state: null
  property bool linkConnected: false
  property bool rebuilding: false
  property real lastDaemonStart: 0
  property real lastStateAt: 0
  property real nowTick: 0
  property string daemonMessage: ""
  property bool popupOpen: false
  // Set by the bar while switching popouts; KeyboardPanel reads it off its owner.
  property bool popoutSwitchClosing: false
  // Keyboard cursor across the four switch buttons: 0 CPU, 1 GPU, 2 °C, 3 °F.
  property int cursorIndex: 0

  readonly property string socketPath: {
    var runtime = Quickshell.env("XDG_RUNTIME_DIR")
    if (runtime && runtime !== "") return runtime + "/ocypus-digital-plugin/daemon.sock"
    var configHome = Quickshell.env("XDG_CONFIG_HOME")
    if (!configHome || configHome === "") configHome = Quickshell.env("HOME") + "/.config"
    return configHome + "/ocypus-digital-plugin/daemon.sock"
  }

  readonly property var cooler: root.state && root.state.cooler ? root.state.cooler : null
  readonly property var cpu: root.state && root.state.cpu ? root.state.cpu : null
  readonly property var gpu: root.state && root.state.gpu ? root.state.gpu : null
  readonly property var memory: root.state && root.state.memory ? root.state.memory : null
  readonly property var disks: root.state && root.state.disks ? root.state.disks : []

  readonly property bool coolerConnected: !!(root.cooler && root.cooler.connected)
  readonly property string unit: root.state && root.state.unit === "fahrenheit" ? "fahrenheit" : "celsius"
  readonly property string target: root.state && root.state.target === "gpu" ? "gpu" : "cpu"
  readonly property bool linkStale: root.linkConnected && root.lastStateAt > 0
    && (Date.now() - root.lastStateAt) > 5000

  // ---------- formatting helpers ----------
  function temperatureC(source) {
    if (!source || source.temp_c === undefined || source.temp_c === null) return null
    var n = Number(source.temp_c)
    return isFinite(n) ? n : null
  }

  function formatTemp(valueC, unitName) {
    var c = Number(valueC)
    if (valueC === null || valueC === undefined || !isFinite(c)) return "--"
    // Same maths as ocypusd's display_integer(): the widget mirrors exactly
    // what the cooler's LCD is sent (floor, clamped to 0..999).
    var v = unitName === "fahrenheit" ? (9 / 5) * c + 32 : c
    return String(Math.max(0, Math.min(999, Math.floor(v))))
  }

  function tempWithUnit(valueC, unitName) {
    return root.formatTemp(valueC, unitName) + "°" + (unitName === "fahrenheit" ? "F" : "C")
  }

  function formatPercent(value) {
    if (value === null || value === undefined) return "--"
    var n = Number(value)
    if (!isFinite(n)) return "--"
    return Math.round(n) + "%"
  }

  function formatDecimal(value, digits) {
    if (value === null || value === undefined) return "--"
    var n = Number(value)
    if (!isFinite(n)) return "--"
    return Commons.I18n.formatNumber(n, digits)
  }

  readonly property real cpuTempC: root.temperatureC(root.cpu)
  readonly property real gpuTempC: root.temperatureC(root.gpu)
  readonly property real targetTempC: root.target === "gpu" ? root.gpuTempC : root.cpuTempC
  readonly property string activeSensor: root.target === "gpu"
    ? (root.state && root.state.gpu_sensor_active ? root.state.gpu_sensor_active : "")
    : (root.state && root.state.cpu_sensor_active ? root.state.cpu_sensor_active : "")
  readonly property string barTemperature: root.targetTempC === null
    ? "--"
    : root.formatTemp(root.targetTempC, root.unit) + "°" + (root.unit === "fahrenheit" ? "F" : "C")

  readonly property string tooltipText: {
    if (!root.state) return strings.t("tooltip.starting")
    var cpuLabel = root.tempWithUnit(root.cpuTempC, root.unit)
    var gpuLabel = root.tempWithUnit(root.gpuTempC, root.unit)
    return root.coolerConnected
      ? strings.t("tooltip.connected").arg(cpuLabel).arg(gpuLabel)
      : strings.t("tooltip.noCooler").arg(cpuLabel).arg(gpuLabel)
  }

  readonly property color ink: Commons.Color.popups.text
  readonly property color mutedInk: Qt.rgba(root.ink.r, root.ink.g, root.ink.b, 0.62)
  readonly property color accentInk: Commons.Color.accent

  Commons.Translations {
    id: strings
    directory: Qt.resolvedUrl("i18n")
  }

  visible: root.hideWhenDisconnected ? root.coolerConnected : true
  implicitWidth: button.implicitWidth
  implicitHeight: button.implicitHeight

  // ---- popup lifecycle and keyboard model ---------------------------------
  // open/close/opened are what Omarchy's shell summon/toggle hotkey routing
  // looks for on a bar-widget root (omarchy-shell shell toggle <id>).
  readonly property bool opened: root.popupOpen

  function open() {
    root.popupOpen = true
  }

  function close() {
    root.popupOpen = false
  }

  function toggle() {
    if (root.popupOpen) root.close()
    else root.open()
  }

  function closeForPopoutSwitch() {
    root.popoutSwitchClosing = true
    root.close()
    Qt.callLater(function() { root.popoutSwitchClosing = false })
  }

  onPopupOpenChanged: {
    if (root.popupOpen) root.syncCursorToSelection()
  }

  // Land the keyboard cursor on the active choice every time the popup opens.
  function syncCursorToSelection() {
    root.cursorIndex = (root.target === "gpu" ? 1 : 0) + (root.unit === "fahrenheit" ? 2 : 0)
  }

  function moveCursorH(delta) {
    root.cursorIndex = Math.max(0, Math.min(3, root.cursorIndex + delta))
  }

  function moveCursorTab(direction) {
    root.cursorIndex = (root.cursorIndex + direction + 4) % 4
  }

  function applyCursor() {
    switch (root.cursorIndex) {
    case 0:
      if (root.target !== "cpu") root.sendCommand({ "cmd": "set_target", "value": "cpu" })
      break
    case 1:
      if (root.target !== "gpu") root.sendCommand({ "cmd": "set_target", "value": "gpu" })
      break
    case 2:
      if (root.unit !== "celsius") root.sendCommand({ "cmd": "set_unit", "value": "celsius" })
      break
    case 3:
      if (root.unit !== "fahrenheit") root.sendCommand({ "cmd": "set_unit", "value": "fahrenheit" })
      break
    }
  }

  function sendCommand(command) {
    var sock = root.sock
    if (!sock || !sock.connected) {
      root.syncSocket()
      return false
    }
    var line = JSON.stringify(command) + "\n"
    var ok = sock.write(line)
    sock.flush()
    return ok
  }

  function syncSocket() {
    var sock = root.sock
    if (sock && !sock.connected) sock.connected = true
  }

  function startDaemon() {
    if (daemonProc.running) return
    var now = Date.now()
    if (now - root.lastDaemonStart < 3000) return
    root.lastDaemonStart = now
    daemonProc.running = true
  }

  function handleMessage(raw) {
    var msg
    try {
      msg = JSON.parse(raw)
    } catch (e) {
      return
    }
    if (!msg || typeof msg !== "object") return
    if (msg.type === "state") {
      root.state = msg
      root.lastStateAt = Date.now()
      root.daemonMessage = ""
    } else if (msg.type === "error") {
      root.daemonMessage = String(msg.message || "daemon error")
    }
  }

  function watchdogTick() {
    root.nowTick = Date.now()
    if (!daemonProc.running && !root.linkConnected) root.startDaemon()
    if (!root.linkConnected || root.linkStale) {
      if (!root.rebuilding) {
        root.rebuilding = true
        sockLoader.active = false
        rebuildTimer.restart()
      }
    }
  }

  Component.onCompleted: {
    root.startDaemon()
    root.syncSocket()
  }

  Component.onDestruction: {
    if (root.sock && root.sock.connected) root.sock.connected = false
  }

  Process {
    id: daemonProc
    command: [root.daemonBinary]
    onExited: function(exitCode) {
      if (exitCode !== 0) console.log("[ocypus-digital] helper exited " + exitCode)
    }
  }

  // A Socket whose peer dies cannot be revived by re-assigning connected/path,
  // so the socket lives in a Loader and is rebuilt on the watchdog tick.
  Loader {
    id: sockLoader
    active: true
    sourceComponent: socketComponent
    onLoaded: root.syncSocket()
  }

  Component {
    id: socketComponent
    Socket {
      id: sockObject
      path: root.socketPath
      parser: SplitParser {
        onRead: function(line) {
          if (String(line).trim() !== "") root.handleMessage(line)
        }
      }
      onConnectionStateChanged: {
        var now = sockObject.connected === true
        if (!now) {
          root.linkConnected = false
          return
        }
        root.linkConnected = true
        root.lastStateAt = Date.now()
        root.sendCommand({ "cmd": "get" })
      }
      onError: function(error) {
        root.linkConnected = false
      }
      Component.onCompleted: {
        if (!sockObject.connected) sockObject.connected = true
      }
    }
  }

  readonly property var sock: sockLoader.item

  Timer {
    id: rebuildTimer
    interval: 150
    repeat: false
    onTriggered: {
      sockLoader.active = true
      root.rebuilding = false
      root.syncSocket()
    }
  }

  Timer {
    id: watchdog
    interval: 500
    repeat: true
    running: true
    onTriggered: root.watchdogTick()
  }

  BarIconButton {
    id: button
    anchors.fill: parent
    bar: root.bar
    text: "󰔏"
    // Vertical bars are icon-only: the temperature is still in the tooltip.
    labelText: root.showLabel && !root.vertical && root.state ? root.barTemperature : ""
    tooltipText: root.tooltipText
    dimmed: !root.coolerConnected
    onPressed: function(mouseButton) {
      if (mouseButton === Qt.RightButton) {
        root.sendCommand({ "cmd": "toggle_unit" })
      } else if (mouseButton === Qt.MiddleButton) {
        root.sendCommand({ "cmd": "toggle_target" })
      } else {
        root.toggle()
      }
    }
  }

  // KeyboardPanel (instead of PopupCard) is the kit's keyboard-capable card:
  // it takes keyboard focus while open, closes on Esc and outside clicks, and
  // hands the loaded PanelKeyCatcher the first look at every key.
  KeyboardPanel {
    id: popup
    anchorItem: root
    bar: root.bar
    owner: root
    open: root.popupOpen
    centerOnBar: false
    focusTarget: popup.loadedContent
    contentWidth: popup.fittedContentWidth(Style.space(330))
    contentHeight: popup.fittedContentHeight(popup.loadedContentHeight)

    content: PanelKeyCatcher {
      id: keyCatcher
      implicitHeight: column.implicitHeight
      onMoveRequested: function(dx, dy) {
        if (dx !== 0) root.moveCursorH(dx)
        else if (dy !== 0) root.moveCursorH(dy)
      }
      onActivateRequested: root.applyCursor()
      onCloseRequested: root.close()
      onTabRequested: function(direction) { root.moveCursorTab(direction) }
      onTextKey: function(text, modifiers) {
        var idx = "1234".indexOf(text)
        if (idx >= 0) {
          root.cursorIndex = idx
          root.applyCursor()
        }
      }

      Column {
        id: column
        width: parent.width
        spacing: Style.space(10)

        // Header: name + connection state
        Item {
          width: parent.width
          height: headerRow.implicitHeight

          Row {
            id: headerRow
            anchors.left: parent.left
            anchors.verticalCenter: parent.verticalCenter
            spacing: Style.space(7)

            Text {
              textFormat: Text.PlainText
              text: "󰔏"
              color: root.ink
              font.family: Style.font.family
              font.pixelSize: Style.font.iconLarge
              anchors.verticalCenter: parent.verticalCenter
            }
            Text {
              textFormat: Text.PlainText
              text: strings.t("title")
              color: root.ink
              font.family: Style.font.family
              font.pixelSize: Style.font.subtitle
              font.bold: true
              anchors.verticalCenter: parent.verticalCenter
            }
          }

          Row {
            anchors.right: parent.right
            anchors.verticalCenter: parent.verticalCenter
            spacing: Style.space(6)

            Rectangle {
              width: Style.space(7)
              height: width
              radius: width / 2
              anchors.verticalCenter: parent.verticalCenter
              color: root.coolerConnected ? root.accentInk : root.mutedInk
            }
            Text {
              textFormat: Text.PlainText
              text: !root.state
                ? strings.t("status.starting")
                : (root.coolerConnected ? strings.t("status.connected") : strings.t("status.noCooler"))
              color: root.mutedInk
              font.family: Style.font.family
              font.pixelSize: Style.font.caption
              anchors.verticalCenter: parent.verticalCenter
            }
          }
        }

        // Hero reading
        Row {
          width: parent.width
          spacing: Style.space(12)

          Text {
            id: heroTemp
            textFormat: Text.PlainText
            text: root.state && root.targetTempC !== null
              ? root.formatTemp(root.targetTempC, root.unit) + "°"
              : "--"
            color: root.ink
            font.family: Style.font.family
            font.pixelSize: Math.round(Style.font.display * 1.9)
            font.bold: true
            anchors.verticalCenter: parent.verticalCenter
          }

          Column {
            anchors.verticalCenter: parent.verticalCenter
            spacing: Style.space(2)
            width: parent.width - heroTemp.width - Style.space(12)

            Text {
              textFormat: Text.PlainText
              text: (root.target === "gpu" ? strings.t("hero.gpu") : strings.t("hero.cpu"))
                + " · " + (root.unit === "fahrenheit" ? strings.t("label.fahrenheit") : strings.t("label.celsius"))
              color: root.ink
              font.family: Style.font.family
              font.pixelSize: Style.font.body
              font.bold: true
            }
            Text {
              textFormat: Text.PlainText
              text: root.state && root.activeSensor !== "" ? root.activeSensor : strings.t("hero.noReading")
              color: root.mutedInk
              font.family: Style.font.family
              font.pixelSize: Style.font.bodySmall
              elide: Text.ElideRight
              width: parent.width
            }
            Text {
              textFormat: Text.PlainText
              text: root.state
                ? (root.target === "gpu"
                    ? strings.t("hero.cpu") + " " + root.tempWithUnit(root.cpuTempC, root.unit)
                    : strings.t("hero.gpu") + " " + root.tempWithUnit(root.gpuTempC, root.unit))
                : ""
              color: root.mutedInk
              font.family: Style.font.family
              font.pixelSize: Style.font.bodySmall
            }
          }
        }

        // Target and unit switches
        Row {
          width: parent.width
          spacing: Style.space(12)

          ButtonGroup {
            id: targetGroup
            options: [
              { "value": "cpu", "label": strings.t("label.cpu") },
              { "value": "gpu", "label": strings.t("label.gpu") }
            ]
            value: root.target
            foreground: root.ink
            accent: root.accentInk
            cursorIndex: root.popupOpen && root.cursorIndex <= 1 ? root.cursorIndex : -1
            onHovered: function(index, isHovered) {
              if (isHovered) root.cursorIndex = index
            }
            onChanged: function(v) {
              root.cursorIndex = v === "gpu" ? 1 : 0
              root.sendCommand({ "cmd": "set_target", "value": v })
            }
          }

          ButtonGroup {
            id: unitGroup
            options: [
              { "value": "celsius", "label": strings.t("label.celsius") },
              { "value": "fahrenheit", "label": strings.t("label.fahrenheit") }
            ]
            value: root.unit
            foreground: root.ink
            accent: root.accentInk
            cursorIndex: root.popupOpen && root.cursorIndex >= 2 ? root.cursorIndex - 2 : -1
            onHovered: function(index, isHovered) {
              if (isHovered) root.cursorIndex = 2 + index
            }
            onChanged: function(v) {
              root.cursorIndex = v === "fahrenheit" ? 3 : 2
              root.sendCommand({ "cmd": "set_unit", "value": v })
            }
          }
        }

        PanelSeparator {
          foreground: root.ink
        }

        // Live system snapshot
        Row {
          width: parent.width
          spacing: Style.space(6)

          Column {
            width: (parent.width - Style.space(18)) / 4
            spacing: Style.space(2)
            Text {
              textFormat: Text.PlainText
              text: strings.t("stats.cpuLoad")
              color: root.mutedInk
              font.family: Style.font.family
              font.pixelSize: Style.font.caption
            }
            Text {
              textFormat: Text.PlainText
              text: root.cpu ? root.formatDecimal(root.cpu.load_pct, 0) + "%" : "--"
              color: root.ink
              font.family: Style.font.family
              font.pixelSize: Style.font.body
              font.bold: true
            }
          }

          Column {
            width: (parent.width - Style.space(18)) / 4
            spacing: Style.space(2)
            Text {
              textFormat: Text.PlainText
              text: strings.t("stats.gpuLoad")
              color: root.mutedInk
              font.family: Style.font.family
              font.pixelSize: Style.font.caption
            }
            Text {
              textFormat: Text.PlainText
              text: root.gpu && root.gpu.load_pct !== null && root.gpu.load_pct !== undefined
                ? root.formatPercent(root.gpu.load_pct)
                : "--"
              color: root.ink
              font.family: Style.font.family
              font.pixelSize: Style.font.body
              font.bold: true
            }
          }

          Column {
            width: (parent.width - Style.space(18)) / 4
            spacing: Style.space(2)
            Text {
              textFormat: Text.PlainText
              text: strings.t("stats.memory")
              color: root.mutedInk
              font.family: Style.font.family
              font.pixelSize: Style.font.caption
            }
            Text {
              textFormat: Text.PlainText
              text: root.memory ? root.formatDecimal(root.memory.used_pct, 0) + "%" : "--"
              color: root.ink
              font.family: Style.font.family
              font.pixelSize: Style.font.body
              font.bold: true
            }
          }

          Column {
            width: (parent.width - Style.space(18)) / 4
            spacing: Style.space(2)
            Text {
              textFormat: Text.PlainText
              text: strings.t("stats.disk")
              color: root.mutedInk
              font.family: Style.font.family
              font.pixelSize: Style.font.caption
            }
            Text {
              textFormat: Text.PlainText
              text: root.disks.length > 0 && root.disks[0].temp_c !== null && root.disks[0].temp_c !== undefined
                ? root.formatTemp(root.disks[0].temp_c, root.unit) + "°" + (root.unit === "fahrenheit" ? "F" : "C")
                : "--"
              color: root.ink
              font.family: Style.font.family
              font.pixelSize: Style.font.body
              font.bold: true
            }
          }
        }

        PanelSeparator {
          foreground: root.ink
        }

        // Cooler status / error hints
        Column {
          width: parent.width
          spacing: Style.space(3)

          Text {
            textFormat: Text.PlainText
            text: root.coolerConnected && root.cooler && root.cooler.path
              ? strings.t("cooler.connected").arg(String(root.cooler.path))
              : strings.t("cooler.noCooler")
            color: root.coolerConnected ? root.ink : root.mutedInk
            font.family: Style.font.family
            font.pixelSize: Style.font.bodySmall
            width: parent.width
            wrapMode: Text.WordWrap
          }

          Text {
            textFormat: Text.PlainText
            visible: text !== ""
            text: {
              if (root.daemonMessage !== "") return root.daemonMessage
              if (!root.state) return strings.t("status.helperDown")
              if (root.cooler && root.cooler.error) return String(root.cooler.error)
              if (!root.coolerConnected) return strings.t("cooler.hint")
              return ""
            }
            color: root.mutedInk
            font.family: Style.font.family
            font.pixelSize: Style.font.caption
            width: parent.width
            wrapMode: Text.WordWrap
          }
        }

        // Short in-popup key guide; the full table lives in README.md.
        Text {
          textFormat: Text.PlainText
          text: strings.t("keys.hint")
          color: root.mutedInk
          font.family: Style.font.family
          font.pixelSize: Style.font.caption
          width: parent.width
          wrapMode: Text.WordWrap
        }

        Text {
          textFormat: Text.PlainText
          text: strings.t("footer").arg(String(root.state && root.state.version ? root.state.version : root.pluginVersion))
          color: root.mutedInk
          font.family: Style.font.family
          font.pixelSize: Style.font.caption
        }
      }
    }
  }

  readonly property string pluginVersion: "0.1.0"
}
