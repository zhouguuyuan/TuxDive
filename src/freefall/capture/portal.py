"""Wayland ScreenCast: one authorized Rust helper per capture session."""

from __future__ import annotations

import asyncio
import os
import socket
import struct
import subprocess
import sys
from contextlib import suppress
from pathlib import Path

from PIL import Image

from ..types import DisplayGeometry
from .backends import CaptureError
from .gate import downscale

# Only run the helper installed alongside this Python, never a PATH lookup.
HELPER = Path(sys.executable).with_name("freefall-portal")
INSTALL_HINT = "Wayland needs freefall-portal. Run make linux-portal and use .venv/bin/freefall."
_HEADER = struct.Struct(">II")  # width, height, followed by packed RGB8


def installed() -> bool:
    return HELPER.is_file() and os.access(HELPER, os.X_OK)


class PortalBackend:
    name = "wayland-pipewire"

    async def open(self, index: int) -> DisplayGeometry:
        if index:
            raise CaptureError("Use --display 0 on Wayland and choose the monitor in the screen sharing dialog.")
        if not installed():
            raise CaptureError(INSTALL_HINT)
        self.sock, peer = socket.socketpair()
        try:
            with peer:
                self.proc = subprocess.Popen([HELPER], stdin=peer, stdout=peer)
        except BaseException:
            self.sock.close()
            raise
        self.reader = self.sock.makefile("rb")
        try:
            # The picker can stay open much longer than the brain's first-frame timeout.
            self.first: Image.Image | None = await asyncio.to_thread(self._read, 135)
            w, h = self.first.size
            return DisplayGeometry(1, 0, 0, w, h, scale=1)
        except BaseException:
            self.close()
            raise

    def _read(self, timeout: float) -> Image.Image:
        try:
            self.sock.settimeout(timeout)
            self.sock.sendall(b"\x01")
            header = self.reader.read(_HEADER.size)
            if len(header) != _HEADER.size:
                raise CaptureError("Screen sharing cancelled or stopped. Check the desktop portal and PipeWire.")
            w, h = _HEADER.unpack(header)
            if not w or not h or w * h > 40_000_000:
                raise CaptureError("Invalid or oversized PipeWire frame")
            data = self.reader.read(w * h * 3)
            if len(data) != w * h * 3:
                raise CaptureError("Truncated PipeWire frame")
        except (ConnectionError, TimeoutError) as exc:
            raise CaptureError(
                "Screen sharing cancelled, timed out or disconnected. Restart and select a monitor."
            ) from exc
        except OSError as exc:
            raise CaptureError(f"Wayland screen sharing failed: {exc}") from exc
        return Image.frombytes("RGB", (w, h), data)

    def grab(self, display: DisplayGeometry, max_edge: int) -> Image.Image:
        image, self.first = self.first, None
        if image is None:
            image = self._read(2)
        if image.size != (display.width_pt, display.height_pt):
            raise CaptureError("Shared display size changed. Restart screen sharing.")
        return downscale(image, max_edge)

    def close(self) -> None:
        # Wake a pending read even if the user hasn't answered the picker yet.
        with suppress(OSError):
            self.sock.shutdown(socket.SHUT_RDWR)
        self.reader.close()
        self.sock.close()
        try:
            self.proc.wait(timeout=0.5)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            self.proc.wait()
