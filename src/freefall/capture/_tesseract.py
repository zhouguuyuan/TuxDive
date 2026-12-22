"""Local grayscale OCR. Only the isolated child loads libtesseract."""

from __future__ import annotations

import os
import socket
import struct
import subprocess
import sys
import threading
from time import monotonic

_REQUEST = struct.Struct("!IIB")
_LENGTH = struct.Struct("!I")
_MAX_TSV = 4 * 1024 * 1024


def _serve(lang: str):
    import ctypes as c

    lib = c.CDLL("libtesseract.so.5")
    ptr, integer, string = c.c_void_p, c.c_int, c.c_char_p

    def api(name, result, *args):
        fn = getattr(lib, "Tess" + name)
        fn.restype, fn.argtypes = result, args
        return fn

    create = api("BaseAPICreate", ptr)
    delete = api("BaseAPIDelete", None, ptr)
    init = api("BaseAPIInit3", integer, ptr, string, string)
    mode = api("BaseAPISetPageSegMode", None, ptr, integer)
    image = api("BaseAPISetImage", None, ptr, string, integer, integer, integer, integer)
    recognize = api("BaseAPIRecognize", integer, ptr, ptr)
    tsv = api("BaseAPIGetTsvText", ptr, ptr, integer)
    free = api("DeleteText", None, ptr)
    clear = api("BaseAPIClear", None, ptr)
    reset = api("BaseAPIClearAdaptiveClassifier", None, ptr)
    handle = create()
    if not handle:
        return
    try:
        if init(handle, None, lang.encode()):
            return
        source, sink = sys.stdin.buffer, sys.stdout.buffer
        while header := source.read(_REQUEST.size):
            width, height, psm = _REQUEST.unpack(header)
            if not 0 < width * height <= 8_388_608 or psm not in (3, 11):
                return
            pixels = source.read(width * height)
            if len(pixels) != width * height:
                return
            mode(handle, psm)
            image(handle, pixels, width, height, 1, width)
            del pixels  # SetImage 已复制像素，不让请求缓冲区存活到下一帧。
            if recognize(handle, None):
                return
            text = tsv(handle, 0)
            if not text:
                return
            try:
                data = c.string_at(text)
            finally:
                free(text)
            clear(handle)
            reset(handle)
            if len(data) > _MAX_TSV:
                return
            sink.write(_LENGTH.pack(len(data)))
            sink.write(data)
            sink.flush()
            del data
    finally:
        delete(handle)


def _remaining(deadline):
    left = deadline - monotonic()
    if left <= 0:
        raise TimeoutError
    return left


def _receive(sock, size, deadline):
    data = bytearray(size)
    view = memoryview(data)
    while view:
        sock.settimeout(_remaining(deadline))
        n = sock.recv_into(view)
        if not n:
            raise EOFError
        view = view[n:]
    return data


class OCRWorker:
    """Single-reader worker. The session can revoke it from another thread."""

    def __init__(self):
        self._lock = threading.Lock()
        self._closed = False
        self._context = None
        self._process = None
        self._socket = None
        self._fallback = False

    def bind(self, context):
        if context != self._context:
            self._stop()
            self._context = context
            self._fallback = False

    def close(self):
        with self._lock:
            self._closed = True
        self._stop()

    def __del__(self):
        self.close()

    def _stop(self):
        with self._lock:
            if self._process is not None:
                self._process.kill()
                self._process.wait()
                self._process = None
            if self._socket is not None:
                self._socket.close()
                self._socket = None

    def _connect(self, lang, env):
        with self._lock:
            if self._closed:
                raise OSError("OCR session closed")
            if self._socket is None:
                self._socket, child = socket.socketpair()
                with child:
                    self._process = subprocess.Popen(
                        [sys.executable, "-I", "-S", __file__, lang],
                        stdin=child.fileno(),
                        stdout=child.fileno(),
                        stderr=subprocess.DEVNULL,
                        env=env,
                    )
            return self._socket

    def read(self, exe, lang, psm, size, pixels, timeout):
        deadline = monotonic() + timeout
        env = {"OMP_THREAD_LIMIT": "1", "LC_ALL": "C.UTF-8"}
        if "TESSDATA_PREFIX" in os.environ:
            env["TESSDATA_PREFIX"] = os.environ["TESSDATA_PREFIX"]
        width, height = size
        if sys.platform == "linux" and os.environ.get("TUXDIVE_OCR_ENGINE") != "cli" and not self._fallback:
            try:
                sock = self._connect(lang, env)
                sock.settimeout(_remaining(deadline))
                sock.sendall(_REQUEST.pack(width, height, int(psm)))
                sock.settimeout(_remaining(deadline))
                sock.sendall(pixels)
                (length,) = _LENGTH.unpack(_receive(sock, _LENGTH.size, deadline))
                if length > _MAX_TSV:
                    raise OSError("oversized OCR reply")
                return _receive(sock, length, deadline)
            except TimeoutError:
                self._stop()
                raise
            except (EOFError, OSError):
                # 库缺失、协议错误或原生崩溃：本上下文不再尝试加载，回退不重置时限。
                self._stop()
                self._fallback = True
        pgm = f"P5\n{width} {height}\n255\n".encode() + pixels
        with self._lock:
            if self._closed:
                raise OSError("OCR session closed")
            _remaining(deadline)
            self._process = proc = subprocess.Popen(
                [exe, "stdin", "stdout", "-l", lang, "--psm", psm, "-c", "tessedit_create_tsv=1"],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.DEVNULL,
                env=env,
            )
        try:
            with proc:
                try:
                    output, _ = proc.communicate(pgm, timeout=_remaining(deadline))
                except (TimeoutError, subprocess.TimeoutExpired) as exc:
                    proc.kill()
                    raise TimeoutError from exc
                if proc.returncode:
                    raise OSError("Tesseract failed")
                return output
        finally:
            self._stop()


if __name__ == "__main__":
    _serve(sys.argv[1])
