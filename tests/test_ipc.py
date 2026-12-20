#!/usr/bin/env python3
"""End-to-end check of the ocypusd socket protocol.

Starts the release binary with throwaway XDG_CONFIG_HOME / XDG_RUNTIME_DIR
directories (so it never touches the user's real settings or socket), then
exercises state snapshots, unit/target switching, config persistence, error
replies, ping and clean SIGTERM shutdown. No cooler is required: on a machine
without an iota A40 the cooler block simply reports connected=false.

Usage: tests/test_ipc.py [path-to-ocypusd]
"""

import json
import os
import shutil
import signal
import socket
import stat
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DEFAULT_BIN = ROOT / "backend" / "target" / "release" / "ocypusd"


class Client:
    def __init__(self, path):
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.sock.settimeout(5)
        self.sock.connect(path)
        self.file = self.sock.makefile("rwb", buffering=0)

    def read(self):
        line = self.file.readline()
        if not line:
            raise AssertionError("daemon closed the connection")
        return json.loads(line)

    def wait_state(self, predicate, what, limit=12):
        # 1 Hz broadcasts can interleave with direct replies, so skip anything
        # that does not match yet.
        for _ in range(limit):
            msg = self.read()
            if msg.get("type") == "state" and predicate(msg):
                return msg
        raise AssertionError("timed out waiting for state: " + what)

    def wait_message(self, predicate, what, limit=8):
        for _ in range(limit):
            msg = self.read()
            if predicate(msg):
                return msg
        raise AssertionError("timed out waiting for message: " + what)

    def send(self, command):
        self.file.write((json.dumps(command) + "\n").encode())

    def close(self):
        try:
            self.sock.close()
        except OSError:
            pass


def test_replaces_older_instance(binary):
    """A new helper takes over from a running helper with a different version."""
    tmp = Path(tempfile.mkdtemp(prefix="ocypusd-handoff-"))
    env = dict(os.environ)
    env["XDG_CONFIG_HOME"] = str(tmp / "config")
    env["XDG_RUNTIME_DIR"] = str(tmp / "run")
    env["HOME"] = str(tmp / "home")
    (tmp / "run").mkdir(parents=True)
    (tmp / "home").mkdir()
    sock_path = tmp / "run" / "ocypus-digital-plugin" / "daemon.sock"
    sock_path.parent.mkdir(parents=True)

    ready = threading.Event()
    shutdown_seen = threading.Event()

    def fake_old():
        srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        try:
            srv.bind(str(sock_path))
            srv.listen(4)
            ready.set()
            conn, _ = srv.accept()
            with conn:
                data = b""
                while b"\n" not in data:
                    chunk = conn.recv(4096)
                    if not chunk:
                        return
                    data += chunk
                conn.sendall(b'{"type":"pong","version":"0.0.0"}\n')
                data = b""
                while b"\n" not in data:
                    chunk = conn.recv(4096)
                    if not chunk:
                        break
                    data += chunk
                if b"shutdown" in data:
                    shutdown_seen.set()
        finally:
            srv.close()
            try:
                sock_path.unlink()
            except FileNotFoundError:
                pass

    old = threading.Thread(target=fake_old, daemon=True)
    old.start()
    assert ready.wait(2), "fake older helper did not start"

    proc = subprocess.Popen(
        [str(binary)], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True
    )
    try:
        client = None
        deadline = time.time() + 5
        while time.time() < deadline:
            if shutdown_seen.is_set() and sock_path.exists():
                try:
                    candidate = Client(str(sock_path))
                    state = candidate.wait_state(lambda m: True, "handoff state")
                    if state["version"] != "0.0.0":
                        client = candidate
                        break
                    candidate.close()
                except (OSError, AssertionError):
                    pass
            time.sleep(0.05)
        assert shutdown_seen.is_set(), "new helper did not ask the older instance to shut down"
        assert client is not None, "new helper did not take over the socket"
        client.send({"cmd": "shutdown"})
        client.close()
        proc.wait(timeout=5)
        assert proc.returncode == 0, f"helper exit code {proc.returncode}: {proc.stderr.read()}"
        assert not sock_path.exists(), "helper left its socket behind after shutdown command"
        print("version handoff and shutdown command ok")
    finally:
        if proc.poll() is None:
            proc.kill()
            proc.wait()
        shutil.rmtree(tmp, ignore_errors=True)


def main():
    binary = Path(sys.argv[1]) if len(sys.argv) > 1 else DEFAULT_BIN
    if not binary.exists():
        raise SystemExit(f"missing {binary}; build it with: cargo build --release --manifest-path backend/Cargo.toml")

    tmp = Path(tempfile.mkdtemp(prefix="ocypusd-test-"))
    env = dict(os.environ)
    env["XDG_CONFIG_HOME"] = str(tmp / "config")
    env["XDG_RUNTIME_DIR"] = str(tmp / "run")
    env["HOME"] = str(tmp / "home")
    (tmp / "run").mkdir(parents=True)
    (tmp / "home").mkdir()
    sock_path = tmp / "run" / "ocypus-digital-plugin" / "daemon.sock"
    cfg_path = tmp / "config" / "ocypus-digital-plugin" / "config.json"

    proc = subprocess.Popen([str(binary)], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True)
    try:
        deadline = time.time() + 5
        while not sock_path.exists():
            if proc.poll() is not None:
                raise AssertionError("daemon exited early: " + proc.stderr.read())
            if time.time() > deadline:
                raise AssertionError("socket never appeared")
            time.sleep(0.05)

        client = Client(str(sock_path))
        first = client.wait_state(lambda m: True, "first snapshot")
        for key in ("version", "unit", "target", "cpu", "gpu", "cooler", "disks", "timestamp_ms"):
            assert key in first, f"missing key {key}"
        assert first["unit"] == "celsius" and first["target"] == "cpu", first["unit"]
        assert first["display_unit"] == "C"
        assert "connected" in first["cooler"]
        c = first["cpu"]["temp_c"]
        expected = None if c is None else max(0, min(999, int(c)))
        assert first["display_temp_value"] == expected, (first["display_temp_value"], expected)
        assert isinstance(first["cpu"]["load_pct"], (int, float))
        print("first state ok:", first["cpu"]["temp_c"], "C, display", first["display_temp_value"], first["display_unit"])

        # ping -> pong
        client.send({"cmd": "ping"})
        pong = client.wait_message(lambda m: m.get("type") == "pong", "pong")
        assert pong["version"] == first["version"], pong
        print("ping ok:", pong["version"])

        # unit switch persists to config.json
        client.send({"cmd": "set_unit", "value": "fahrenheit"})
        msg = client.wait_state(lambda m: m["unit"] == "fahrenheit", "fahrenheit")
        assert msg["display_unit"] == "F"
        saved = json.loads(cfg_path.read_text())
        assert saved["unit"] == "fahrenheit" and saved["target"] == "cpu", saved
        print("set_unit ok: display", msg["display_temp_value"], "F")

        # target switch persists
        client.send({"cmd": "set_target", "value": "gpu"})
        msg = client.wait_state(lambda m: m["target"] == "gpu", "gpu target")
        saved = json.loads(cfg_path.read_text())
        assert saved["target"] == "gpu", saved
        gpu_c = msg["gpu"]["temp_c"]
        if gpu_c is not None:
            expect = max(0, min(999, int((9 / 5) * gpu_c + 32)))
            assert msg["display_temp_value"] == expect, (msg["display_temp_value"], expect)
        print("set_target ok: gpu temp", gpu_c, "C -> display", msg["display_temp_value"], msg["display_unit"])

        # toggles
        client.send({"cmd": "toggle_unit"})
        msg = client.wait_state(lambda m: m["unit"] == "celsius", "toggle_unit")
        client.send({"cmd": "toggle_target"})
        msg = client.wait_state(lambda m: m["target"] == "cpu", "toggle_target")
        saved = json.loads(cfg_path.read_text())
        assert saved["unit"] == "celsius" and saved["target"] == "cpu", saved
        print("toggles ok")

        # sensor override on a missing sensor keeps the automatic reading
        client.send({"cmd": "set_sensor", "target": "cpu", "sensor": "definitely-not-a-sensor"})
        msg = client.wait_state(lambda m: m.get("cpu_sensor") == "definitely-not-a-sensor", "sensor override")
        # The unknown override falls back to the automatic sensor reading.
        if msg["cpu"]["temp_c"] is not None:
            assert msg["cpu_sensor_active"], msg
        client.send({"cmd": "set_sensor", "target": "cpu", "sensor": ""})
        client.wait_state(lambda m: m.get("cpu_sensor") is None, "sensor override cleared")
        print("set_sensor ok")

        # errors are reported without dropping the connection
        client.send({"cmd": "set_unit", "value": "kelvin"})
        err = client.wait_message(lambda m: m.get("type") == "error", "kelvin error")
        assert "kelvin" in err["message"], err
        client.send({"cmd": "nonsense"})
        err = client.wait_message(lambda m: m.get("type") == "error", "unknown command error")
        assert "nonsense" in err["message"], err
        client.send({"cmd": "get"})
        msg = client.wait_state(lambda m: "timestamp_ms" in m, "state after errors")
        print("error replies ok")

        # 1 Hz stream keeps flowing
        t0 = msg["timestamp_ms"]
        msg = client.wait_state(lambda m: m["timestamp_ms"] > t0, "next tick", limit=4)
        assert msg["timestamp_ms"] > t0
        print("stream ok")

        # a second daemon notices the socket is taken and exits without touching anything
        second = subprocess.run([str(binary)], env=env, capture_output=True, text=True, timeout=10)
        assert second.returncode == 0 and "already serving" in second.stderr, (second.returncode, second.stderr)
        print("single instance ok")

        # --- hardening: a misbehaving local client must not stall the daemon ---
        mode = stat.S_IMODE(os.stat(sock_path).st_mode)
        assert mode == 0o600, f"socket mode {oct(mode)}"
        print("socket mode 0600 ok")

        # 1) Oversized command line: daemon closes the connection promptly.
        raw = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        raw.settimeout(3)
        raw.connect(str(sock_path))
        raw.recv(65536)  # initial state
        try:
            raw.sendall(b'{"cmd":"get","pad":"' + b"a" * 100_000 + b'"}\n')
        except (BrokenPipeError, ConnectionResetError, socket.timeout):
            pass
        closed = False
        deadline = time.time() + 3
        while time.time() < deadline:
            try:
                chunk = raw.recv(65536)
            except socket.timeout:
                break
            except ConnectionResetError:
                closed = True
                break
            if not chunk:
                closed = True
                break
        raw.close()
        assert closed, "daemon kept an oversized command line open"
        t_prev = msg["timestamp_ms"]
        msg = client.wait_state(lambda m: m["timestamp_ms"] > t_prev, "state after oversized line", limit=6)
        print("oversized line closed ok, healthy stream continues")

        # 2) Slow reader: tiny receive buffer, never read, flood commands. The
        # daemon caps the output queue and drops the stalled client.
        slow = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        slow.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 4096)
        slow.settimeout(2)
        slow.connect(str(sock_path))
        try:
            slow.sendall(b'{"cmd":"get"}\n' * 5000)
        except (BrokenPipeError, ConnectionResetError, socket.timeout):
            pass
        t_prev = msg["timestamp_ms"]
        msg = client.wait_state(lambda m: m["timestamp_ms"] > t_prev, "state while slow client stalls", limit=6)
        slow_closed = False
        deadline = time.time() + 4
        while time.time() < deadline:
            try:
                chunk = slow.recv(65536)
            except socket.timeout:
                break
            except ConnectionResetError:
                slow_closed = True
                break
            if not chunk:
                slow_closed = True
                break
        slow.close()
        assert slow_closed, "daemon kept a non-reading client with a full queue"
        print("slow reader bounded and dropped ok, healthy stream continues")

        # 3) Connection cap: fill the remaining slots, then confirm the next
        # connection is closed immediately and slots free up after cleanup.
        extras = []
        accepted = 0
        rejected = False
        for _ in range(40):
            s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            s.settimeout(2)
            s.connect(str(sock_path))
            try:
                data = s.recv(1)
            except socket.timeout:
                data = b"?"
            if data:
                accepted += 1
                extras.append(s)
            else:
                s.close()
                rejected = True
                break
        assert rejected, "daemon accepted more than MAX_CLIENTS connections"
        assert accepted == 15, f"expected 15 extra clients (16 incl. widget), got {accepted}"
        for s in extras:
            s.close()

        probe = None
        deadline = time.time() + 5
        while time.time() < deadline:
            s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            s.settimeout(2)
            try:
                s.connect(str(sock_path))
                line = s.recv(4096)
                if line.startswith(b"{"):
                    probe = s
                    break
            except OSError:
                pass
            s.close()
            time.sleep(0.05)
        assert probe is not None, "daemon did not release connection slots after clients closed"
        probe.close()
        t_prev = msg["timestamp_ms"]
        msg = client.wait_state(lambda m: m["timestamp_ms"] > t_prev, "state after connection cap", limit=6)
        print("connection cap ok:", accepted, "extra accepted, next rejected, slots released")

        client.close()
        proc.send_signal(signal.SIGTERM)
        proc.wait(timeout=5)
    finally:
        if proc.poll() is None:
            proc.send_signal(signal.SIGTERM)
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()
        socket_gone = not sock_path.exists()
        shutil.rmtree(tmp, ignore_errors=True)

    assert proc.returncode == 0, f"daemon exit code {proc.returncode}"
    assert socket_gone, "daemon left its socket file behind after SIGTERM"
    print("PASS: daemon removed its socket and exited cleanly on SIGTERM")

    test_replaces_older_instance(binary)
    print("PASS: version handoff and shutdown command")


if __name__ == "__main__":
    main()
