#!/usr/bin/python3 -I
"""Measure read-only browser DOM/Accessibility snapshots over loopback CDP.

The fixture is synthetic and private: no user profile, cookies, account or real
page is used. This benchmark never clicks, types, evaluates JavaScript, sends
pixels to a model, or connects to a non-loopback address.
"""

from __future__ import annotations

import argparse
import base64
import http.client
import json
import os
from pathlib import Path
import secrets
import socket
import statistics
import subprocess
import tempfile
import time
from typing import Any


HTML = """<!doctype html>
<meta charset="utf-8"><title>TuxDive synthetic form</title>
<main><h1>Settings</h1><form>
%s
</form></main>
<script>document.querySelector('form').addEventListener('submit', e => e.preventDefault());</script>
""" % "\n".join(
    f'<label>Field {i}<input name="field{i}" value="value {i}"></label>'
    f'<button type="button">Action {i}</button>'
    for i in range(1, 14)
)


def chrome_path() -> str:
    candidates = [
        os.environ.get("TUXDIVE_CHROMIUM", ""),
        "/home/andy/.cache/ms-playwright/chromium_headless_shell-1255/chrome-headless-shell-linux64/chrome-headless-shell",
        "/snap/chromium/current/usr/lib/chromium-browser/chrome",
    ]
    for candidate in candidates:
        if candidate and Path(candidate).is_file() and os.access(candidate, os.X_OK):
            return candidate
    raise RuntimeError("no Chromium executable; set TUXDIVE_CHROMIUM")


def wait_active_port(profile: Path) -> tuple[int, str]:
    path = profile / "DevToolsActivePort"
    end = time.monotonic() + 10
    while time.monotonic() < end:
        try:
            lines = path.read_text(encoding="ascii").splitlines()
            if len(lines) >= 2:
                return int(lines[0]), lines[1].strip()
        except (FileNotFoundError, ValueError, OSError):
            pass
        time.sleep(0.02)
    raise RuntimeError("Chromium did not publish DevToolsActivePort")


def json_list(port: int) -> list[dict[str, Any]]:
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
    conn.request("GET", "/json/list")
    response = conn.getresponse()
    if response.status != 200:
        raise RuntimeError(f"CDP target discovery returned HTTP {response.status}")
    data = json.loads(response.read())
    conn.close()
    if not isinstance(data, list):
        raise RuntimeError("CDP target discovery was not a list")
    return data


class Ws:
    def __init__(self, url: str) -> None:
        if not url.startswith("ws://127.0.0.1:"):
            raise RuntimeError("CDP websocket is not loopback")
        authority, path = url[5:].split("/", 1)
        host, port_text = authority.rsplit(":", 1)
        self.sock = socket.create_connection((host, int(port_text)), timeout=5)
        key = base64.b64encode(secrets.token_bytes(16)).decode("ascii")
        request = (
            f"GET /{path} HTTP/1.1\r\nHost: {authority}\r\n"
            f"Upgrade: websocket\r\nConnection: Upgrade\r\n"
            f"Sec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
        ).encode("ascii")
        self.sock.sendall(request)
        reply = self._read_http()
        if not reply.startswith(b"HTTP/1.1 101"):
            raise RuntimeError("CDP websocket handshake failed")
        self.ident = 0

    def _read_http(self) -> bytes:
        data = bytearray()
        while b"\r\n\r\n" not in data:
            chunk = self.sock.recv(4096)
            if not chunk:
                raise RuntimeError("CDP websocket closed during handshake")
            data.extend(chunk)
        return bytes(data)

    def _frame(self, opcode: int, payload: bytes) -> None:
        size = len(payload)
        first = bytes([0x80 | opcode])
        if size < 126:
            header = first + bytes([0x80 | size])
        elif size < 65536:
            header = first + bytes([0x80 | 126]) + size.to_bytes(2, "big")
        else:
            header = first + bytes([0x80 | 127]) + size.to_bytes(8, "big")
        mask = secrets.token_bytes(4)
        self.sock.sendall(header + mask + bytes(b ^ mask[i % 4] for i, b in enumerate(payload)))

    def _read_frame(self) -> tuple[int, bytes]:
        header = self.sock.recv(2)
        if len(header) != 2:
            raise RuntimeError("CDP websocket closed")
        opcode, length = header[0] & 15, header[1] & 127
        if length == 126:
            length = int.from_bytes(self.sock.recv(2), "big")
        elif length == 127:
            length = int.from_bytes(self.sock.recv(8), "big")
        masked = header[1] & 128
        mask = self.sock.recv(4) if masked else b""
        payload = bytearray()
        while len(payload) < length:
            chunk = self.sock.recv(length - len(payload))
            if not chunk:
                raise RuntimeError("CDP websocket truncated frame")
            payload.extend(chunk)
        if masked:
            payload = bytearray(b ^ mask[i % 4] for i, b in enumerate(payload))
        return opcode, bytes(payload)

    def call(self, method: str, params: dict[str, Any] | None = None) -> tuple[dict[str, Any], int]:
        self.ident += 1
        request = {"id": self.ident, "method": method}
        if params is not None:
            request["params"] = params
        raw = json.dumps(request, separators=(",", ":")).encode()
        self._frame(1, raw)
        while True:
            opcode, payload = self._read_frame()
            if opcode == 9:
                self._frame(10, payload)
                continue
            if opcode == 8:
                raise RuntimeError("CDP websocket closed")
            if opcode != 1:
                continue
            result = json.loads(payload)
            if result.get("id") == self.ident:
                if "error" in result:
                    raise RuntimeError(str(result["error"]))
                return result, len(payload)

    def close(self) -> None:
        try:
            self._frame(8, b"")
        except OSError:
            pass
        self.sock.close()


def percentile(samples: list[float], p: float) -> float:
    ordered = sorted(samples)
    return ordered[min(len(ordered) - 1, max(0, round(len(ordered) * p) - 1))]


def measure(ws: Ws, method: str, params: dict[str, Any] | None, repeats: int) -> dict[str, Any]:
    times: list[float] = []
    sizes: list[int] = []
    counts: list[int] = []
    for _ in range(repeats):
        start = time.perf_counter_ns()
        result, payload_bytes = ws.call(method, params)
        times.append((time.perf_counter_ns() - start) / 1_000_000)
        sizes.append(payload_bytes)
        if method == "Accessibility.getFullAXTree":
            counts.append(len(result.get("result", {}).get("nodes", [])))
        elif method == "DOMSnapshot.captureSnapshot":
            counts.append(len(result.get("result", {}).get("documents", [])))
    return {
        "method": method,
        "repeats": repeats,
        "items_median": int(statistics.median(counts)) if counts else None,
        "payload_bytes_median": int(statistics.median(sizes)),
        "median_ms": round(statistics.median(times), 3),
        "p95_ms": round(percentile(times, 0.95), 3),
        "min_ms": round(min(times), 3),
        "max_ms": round(max(times), 3),
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("-n", "--repeats", type=int, default=20)
    args = parser.parse_args()
    if not 1 <= args.repeats <= 100:
        parser.error("--repeats must be between 1 and 100")
    with tempfile.TemporaryDirectory(prefix="tuxdive-cdp-") as root:
        profile = Path(root) / "profile"
        page = Path(root) / "fixture.html"
        page.write_text(HTML, encoding="utf-8")
        proc = subprocess.Popen(
            [chrome_path(), "--headless=new", "--no-sandbox", "--disable-gpu", "--disable-dev-shm-usage",
             "--no-first-run", "--no-default-browser-check", "--remote-debugging-port=0",
             f"--user-data-dir={profile}", f"file://{page}"],
            stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        )
        ws = None
        try:
            port, _ = wait_active_port(profile)
            targets = json_list(port)
            target = next((t for t in targets if t.get("type") == "page" and t.get("webSocketDebuggerUrl")), None)
            if target is None or not str(target["webSocketDebuggerUrl"]).startswith("ws://127.0.0.1:"):
                raise RuntimeError("no loopback page target")
            ws = Ws(str(target["webSocketDebuggerUrl"]))
            enable_started = time.perf_counter_ns()
            ws.call("Accessibility.enable")
            enable_ms = (time.perf_counter_ns() - enable_started) / 1_000_000
            warmup_ax = {}
            for _ in range(3):
                warmup_ax, _ = ws.call("Accessibility.getFullAXTree")
                ws.call("DOMSnapshot.captureSnapshot", {"computedStyles": []})
            result = {
                "method": "cdp-read-only-synthetic-fixture",
                "target_url": "file://synthetic-fixture",
                "target_pid": proc.pid,
                "nodes": len(warmup_ax.get("result", {}).get("nodes", [])),
                "accessibility_enable_ms": round(enable_ms, 3),
                "warmup_rounds": 3,
                "accessibility": measure(ws, "Accessibility.getFullAXTree", None, args.repeats),
                "dom_snapshot": measure(ws, "DOMSnapshot.captureSnapshot", {"computedStyles": []}, args.repeats),
                "browser_screenshot": measure(ws, "Page.captureScreenshot", {"format": "jpeg", "quality": 70}, args.repeats),
                "pixels_sent_to_model": False,
                "input_sent": False,
                "model_called": False,
            }
            print(json.dumps(result, ensure_ascii=False))
            return 0
        except Exception as exc:
            print(json.dumps({"error": f"CDP benchmark failed: {type(exc).__name__}: {exc}"}))
            return 2
        finally:
            if ws is not None:
                ws.close()
            proc.terminate()
            try:
                proc.wait(timeout=3)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()


if __name__ == "__main__":
    raise SystemExit(main())
